//! Retained namespace nodes and filesystem ancestry.
#[cfg(not(test))]
use super::NodeAttrs;
use super::{FileSystem, VNode};
use crate::fs::errno::Errno;
#[cfg(not(test))]
use crate::fs::namei::Resolved;
use crate::sync::SpinLock;
use crate::syscall::errno::{ELOOP, ENAMETOOLONG, ENOENT, ENOMEM};
use alloc::{sync::Arc, vec::Vec};

/// Longest pathname a syscall accepts, counting its terminating NUL (Linux).
/// It limits the text that one call gives or gets, and not how deep a
/// directory may be.
pub const PATH_MAX: usize = 4096;

/// Whether steps from parent to parent have come to where they were before, as
/// they do where damage has left parents that form a loop. Each is compared with one
/// kept from before, at distances that double, so no memory is needed.
pub struct Loop<T> {
    kept: T,
    steps: u64,
    span: u64,
}

impl<T: Copy + PartialEq> Loop<T> {
    pub fn new(first: T) -> Self {
        Self { kept: first, steps: 0, span: 1 }
    }

    pub fn closes(&mut self, at: T) -> bool {
        if at == self.kept {
            return true;
        }
        self.steps += 1;
        if self.steps == self.span {
            (self.kept, self.steps, self.span) = (at, 0, self.span.saturating_mul(2));
        }
        false
    }
}

const HINTS: usize = 64;
const HINT_NAME: usize = 48;

/// The name a directory last had in its parent. A hint is not trusted: it
/// spares the search of the parent's entries only when a lookup of the name in
/// the current parent leads to the directory, which has no other name there.
/// So no rename or removal has to retire one.
#[derive(Clone, Copy)]
struct NameHint {
    mount: usize,
    ino: u64,
    len: u8,
    name: [u8; HINT_NAME],
}

static NAME_HINTS: [SpinLock<Option<NameHint>>; HINTS] = [const { SpinLock::new(None) }; HINTS];

fn hint_slot(node: &VNode) -> &'static SpinLock<Option<NameHint>> {
    &NAME_HINTS[(node.ino as usize ^ (node.ino >> 6) as usize ^ node.mount) % HINTS]
}

fn hinted_name(parent: &VNode, node: &VNode) -> Result<Option<Vec<u8>>, Errno> {
    let hint = *hint_slot(node).lock();
    let Some(hint) = hint.filter(|hint| (hint.mount, hint.ino) == (node.mount, node.ino)) else {
        return Ok(None);
    };
    let name = &hint.name[..usize::from(hint.len)];
    if !matches!(super::path_cache::lookup_attrs(parent, name), Ok(Some(attrs)) if attrs.ino == node.ino) {
        return Ok(None);
    }
    let mut copy = Vec::new();
    copy.try_reserve_exact(name.len()).map_err(|_| Errno(ENOMEM))?;
    copy.extend_from_slice(name);
    Ok(Some(copy))
}

fn keep_hint(node: &VNode, name: &[u8]) {
    if name.len() > HINT_NAME {
        return;
    }
    let mut bytes = [0; HINT_NAME];
    bytes[..name.len()].copy_from_slice(name);
    let hint = NameHint { mount: node.mount, ino: node.ino, len: name.len() as u8, name: bytes };
    *hint_slot(node).lock() = Some(hint);
}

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
    if let Some(name) = hinted_name(&parent, node)? {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_ANC_RECHECK);
        return Ok((parent, name));
    }
    let mut name = None;
    // A readdir call may end early, as getdents64 replies do (BreenFS ends
    // one at a batch boundary after a concurrent edit): resume from its
    // cookie until a call returns no entries.
    let mut cookie = 0;
    loop {
        let mut seen = false;
        let next = fs.readdir(parent.ino, cookie, &mut |entry, _| {
            seen = true;
            if entry.ino != node.ino || entry.name == b"." || entry.name == b".." {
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
    let name = name.ok_or(Errno(ENOENT))?;
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_ANC_SCAN);
    if fs.parent(node.ino)? != parent.ino {
        return Err(Errno(ENOENT));
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_ANC_RECHECK);
    keep_hint(node, &name);
    Ok((parent, name))
}

/// The directory that a removed directory was in, and its name there: `..`
/// leads to it, as on Linux. ENOENT when that directory is gone as well.
pub fn removed_from(node: &VNode) -> Result<Option<(Arc<VNode>, Vec<u8>)>, Errno> {
    let Some(from) = node.map.removed() else { return Ok(None) };
    let parent = node.filesystem.open(from.parent)?;
    if parent.incarnation != from.incarnation {
        return Err(Errno(ENOENT));
    }
    let mut name = Vec::new();
    name.try_reserve_exact(from.name.len()).map_err(|_| Errno(ENOMEM))?;
    name.extend_from_slice(&from.name);
    Ok(Some((parent, name)))
}

/// Ask `ask` of directory `ino` and of each that it is in, up to the top of the filesystem
/// `fs`, until it says no: whether it never did. ELOOP for parents that form a loop, as damage
/// can leave them.
pub fn each_above(fs: &dyn FileSystem, mut ino: u64, mut ask: impl FnMut(u64) -> bool) -> Result<bool, Errno> {
    let mut round = Loop::new(ino);
    while ask(ino) {
        let above = fs.parent(ino)?;
        if above == ino {
            return Ok(true);
        }
        ino = above;
        if round.closes(ino) {
            return Err(Errno(ELOOP));
        }
    }
    Ok(false)
}

/// What a list shows in place of a pathname that is too long to be given: the last name of it,
/// `name`, after the word that getcwd(2) has for a directory without a pathname.
pub fn unreachable(name: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut text = Vec::new();
    text.try_reserve_exact(14 + name.len()).map_err(|_| Errno(ENOMEM))?;
    text.extend_from_slice(b"(unreachable)/");
    text.extend_from_slice(name);
    Ok(text)
}

/// The pathname from directory `root` down to `node`, empty for `root` itself,
/// and whether `node` is below `root`: if not, the pathname starts at the
/// filesystem's top. A rename during the climb can hide a name, so it starts
/// again a few times. ENAMETOOLONG for one that no program could be given.
pub fn path_from(root: u64, node: &Arc<VNode>) -> Result<(Vec<u8>, bool), Errno> {
    let mut tries = 0;
    loop {
        match climb(root, node.clone()) {
            Err(Errno(ENOENT)) if tries < 16 => tries += 1,
            result => return result,
        }
    }
}

fn climb(root: u64, mut node: Arc<VNode>) -> Result<(Vec<u8>, bool), Errno> {
    let mut path: Vec<u8> = Vec::new();
    while node.ino != root && node.filesystem.parent(node.ino)? != node.ino {
        let (parent, name) = parent_name(&node)?;
        if path.len() + name.len() + 1 >= PATH_MAX {
            return Err(Errno(ENAMETOOLONG));
        }
        path.try_reserve(name.len() + 1).map_err(|_| Errno(ENOMEM))?;
        // Built backwards, then turned around: each step is one append.
        path.extend(name.iter().rev());
        path.push(b'/');
        node = parent;
    }
    path.reverse();
    Ok((path, node.ino == root))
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
