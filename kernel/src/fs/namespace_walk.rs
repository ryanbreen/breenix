//! Mount crossings and directory ancestry for pathname resolution.
use super::{path_bytes::Names, *};
use crate::fs::{errno::Errno, vfs::names::Loop};
use crate::process::ProcessId;
use crate::sync::SleepRwLock;
use core::sync::atomic::{AtomicU64, Ordering::SeqCst};

/// Where a walk stands: it uses one mount at a time.
#[derive(Default)]
pub(super) struct Standing {
    /// The use of the mount. None on a virtual filesystem.
    on: Option<MountPin>,
    /// The mount that it could not step onto, since an unmount had taken it.
    pub gone: Option<usize>,
    /// The unlink callback answered, after which the walk may not start again.
    pub edited: bool,
}

impl Standing {
    /// Step onto the mount of `node`, before its filesystem is asked anything.
    pub fn step(&mut self, view: &mounts::NamespaceView, node: Node) -> Result<(), u64> {
        let id = match node {
            Node::Fs(mount, _) => mount.0,
            Node::User(mount, _) => mount as usize,
            Node::Virtual(_) | Node::Object(_) => {
                self.on = None;
                return Ok(());
            }
        };
        if self.on.as_ref().is_some_and(|on| on.id() == id) {
            return Ok(());
        }
        let on = view.pin(id);
        self.gone = on.is_err().then_some(id);
        self.on = Some(on?);
        Ok(())
    }

    /// Leave the use to what the walk found.
    pub fn give(self, result: &mut Result<Option<Resolved<Vec<u8>>>, u64>) {
        if let Ok(Some(found)) = result {
            found.on = self.on;
        }
    }
}

/// The root of the namespace a walk is in, from the walk's copy of the mount
/// table, or the live table for the live view and for another namespace.
pub(super) fn namespace_root(here: &mounts::Here<'_>) -> Node {
    entered_node(here.root())
}

/// What the walk enters where `ask`, a question to `view` or to the live table, finds a mount.
/// One whose filesystem ends is waited for, and then the table has changed: a walk on a copy
/// of it gives up here, and `walk_with_unlink` starts it again on a new one.
pub(super) fn crossing(
    view: &mounts::NamespaceView,
    ask: impl Fn() -> Option<mounts::Entered>,
) -> Result<Option<mounts::Entered>, u64> {
    loop {
        match ask() {
            Some(mounts::Entered::Ending(id)) => mounts::wait_ended(id)?,
            found => return Ok(found),
        };
        if view.stale() {
            return Err(crate::syscall::errno::EAGAIN as u64);
        }
    }
}
/// The frame where `stack` enters a virtual filesystem, the mount entered, and
/// the pathname that filesystem's entries are looked up by.
pub(super) fn entry(stack: &[Frame<'_>]) -> Option<(usize, usize, &'static str)> {
    // The last one: an entry of such a filesystem can be a mount of its own, and of another
    // filesystem too.
    let mut inside = stack.iter().enumerate().rev().take_while(|(_, frame)| matches!(frame.node, Node::Virtual(_)));
    inside.find_map(|(at, frame)| match frame.node {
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

/// The pathname that a virtual filesystem looks up the last entry of `stack` by,
/// wherever it is mounted. None for a stack that is in no such filesystem.
pub(super) fn virtual_text(stack: &[Frame<'_>]) -> Result<Option<Vec<u8>>, u64> {
    let Some((at, _, own)) = entry(stack) else { return Ok(None) };
    let mut names = Names::default();
    for frame in stack[at + 1..].iter().rev() {
        names.push(&frame.name)?;
    }
    names.push(&own.as_bytes()[1..])?;
    names.path().map(Some)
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

/// Put the names of the directories from the top of the mount namespace down to `node` before
/// `names`, or from the directory `root` if that is on the way. Each is named by its parent's
/// current entry. A concurrent rename that removes that entry is ENOENT, and so is a directory
/// that was removed after the one it was in. A removed directory is still below the one it was
/// removed from. The answer is None at `root`, and otherwise the namespace whose top was reached,
/// or `usize::MAX` for the top of a mount that is in none.
pub(super) fn climb(
    mut node: Node, mut pin: Option<Arc<VNode>>, root: Option<Node>, names: &mut Names,
) -> Result<Option<usize>, u64> {
    let mut stands: Option<(Mount, MountPin, u64)> = None;
    while Some(node) != root {
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        let mut lap = crate::profile::Lap::start();
        if let Node::Fs(mount, _) = node {
            if stands.as_ref().is_none_or(|(on, ..)| *on != mount) {
                let (on, top) = mounts::pin_root(mount.0)?;
                stands = Some((mount, on, top));
            }
        }
        let attached = match node {
            Node::Fs(mount, ino) => stands.as_ref().is_some_and(|(.., top)| *top == ino).then_some(mount.0),
            Node::User(mount, ino) => (ino == ufs_abi::payload::ROOT).then_some(mount as usize),
            Node::Virtual(Some((id, _))) | Node::Object(id) => Some(id),
            // Its name is its stack's to give.
            Node::Virtual(None) => return Err(ENOENT as u64),
        };
        if let Some(id) = attached {
            match (mounts::attachment(id), node) {
                (Some(mounts::Attachment::Root(space)), _) => return Ok(Some(space)),
                (Some(mounts::Attachment::On((on, ino), name)), _) => {
                    names.push(&name)?;
                    (node, pin) = (Node::Fs(Mount(on), ino), None);
                }
                (Some(mounts::Attachment::Inside(inside)), _) => {
                    names.push(&inside.below_top().as_bytes()[1..])?;
                    (node, pin) = (Node::Virtual(Some((inside.on, inside.top))), None);
                }
                (None, node) => {
                    if let Node::Virtual(Some((_, own))) = node {
                        names.push(&own.as_bytes()[1..])?;
                    }
                    return Ok(Some(usize::MAX));
                }
            }
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::WORK_ANC_ATTACH);
            continue;
        }
        match node {
            Node::User(mount, ino) => {
                let _on = mounts::pin(mount as usize)?;
                let (parent, name) = crate::fs::ufs::path::parent(mount, ino)?;
                names.push(&name)?;
                node = Node::User(mount, parent);
            }
            Node::Fs(mount, ino) => {
                let held = match pin.take() {
                    Some(held) => held,
                    None => mounts::filesystem(mount.0)?.open(ino)?,
                };
                let (parent, name) = match crate::fs::vfs::names::removed_from(&held)? {
                    Some(place) => place,
                    None => crate::fs::vfs::names::parent_name(&held)?,
                };
                names.push(&name)?;
                (node, pin) = (Node::Fs(mount, parent.ino), Some(parent));
            }
            Node::Virtual(_) | Node::Object(_) => {}
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        lap.lap(crate::profile::WORK_ANC_FRAME);
    }
    Ok(None)
}

/// Renames that are under way, and how many have moved a directory.
static RENAMING: AtomicU64 = AtomicU64::new(0);
static MOVED: AtomicU64 = AtomicU64::new(0);
/// Renames share it, and a walk that they must wait for holds it alone.
fn renames() -> &'static SleepRwLock<()> {
    static RENAMES: spin::Once<SleepRwLock<()>> = spin::Once::new();
    RENAMES.call_once(|| SleepRwLock::new(()))
}

/// `rename`, which edits names, and `moves`, whether a directory may have got another
/// place by it. `between` are the two directories, if it can take a directory from one to the
/// other. The caller has no filesystem locked.
pub(crate) fn renaming<T>(
    between: Option<[&VNode; 2]>, rename: impl FnOnce() -> T, moves: impl FnOnce() -> bool,
) -> T {
    let shared = renames().read();
    let Some([from, to]) = between.filter(|[from, _]| mounts::shows_part(from)) else {
        return renaming_served(rename, moves);
    };
    drop(shared);
    // No other directory moves between the look at where the two are and the rename.
    let _alone = renames().write();
    mounts::leaves_part(from.filesystem.as_ref(), from.mount, [from.ino, to.ino]);
    renaming_served(rename, moves)
}

/// Run `make`, which makes a mount of a part of a filesystem, while nothing is renamed: a
/// rename finds the mount, or came before it (`mounts::leaves_part`).
pub(crate) fn between_renames<T>(make: impl FnOnce() -> T) -> T {
    let _alone = renames().write();
    make()
}

/// `renaming` by a daemon, which no walk waits for: it may be renaming files itself.
pub(crate) fn renaming_served<T>(rename: impl FnOnce() -> T, moves: impl FnOnce() -> bool) -> T {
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

/// The end of a walk that may not leave `root`, if that is not the top of everything
/// (openat2(2)'s RESOLVE_BENEATH and RESOLVE_IN_ROOT), in the last directory of `stack`. While `since`
/// still holds, each directory is where the walk found it. After a rename it is looked at
/// again, from the end up. One that is outside by now is EXDEV, as on Linux, or EAGAIN when
/// the walk took a `..` (`stepped_up`), and so is one that renames leave no time to look at.
/// Without a `..` Linux never says EAGAIN: after a few looks, renames wait for that walk.
pub(super) fn stay_below(root: Option<Node>, stack: &[Frame<'_>], stepped_up: bool, since: Places) -> Result<(), u64> {
    use crate::syscall::errno::EAGAIN;
    let Some(root) = root else { return Ok(()) };
    let last = stack.iter().rev().map(|frame| frame.node).find(|node| matches!(node, Node::Fs(..) | Node::User(..)));
    let (Some(last), Node::Fs(..) | Node::User(..)) = (last, root) else { return Ok(()) };
    let mut since = since;
    let mut below = Ok(true);
    let mut still = None;
    for look in 0..64 {
        if look == 2 && !stepped_up {
            still = Some(renames().write());
        }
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
    drop(still);
    Err(EAGAIN as u64)
}

/// Whether the directory `node` is `root` or is below it.
pub(super) fn is_below(root: Node, mut node: Node) -> Result<bool, Errno> {
    // Parents that form a loop, as damage can leave them, have no top.
    let mut round = Loop::new(node);
    loop {
        if node == root {
            return Ok(true);
        }
        let attached = |id: usize| match mounts::attachment(id) {
            Some(mounts::Attachment::On((on, ino), _)) => Some(Node::Fs(Mount(on), ino)),
            Some(mounts::Attachment::Inside(inside)) => Some(Node::Virtual(Some((inside.on, inside.top)))),
            _ => None,
        };
        let above = match node {
            Node::User(mount, ufs_abi::payload::ROOT) => attached(mount as usize),
            Node::User(mount, directory) => {
                let _on = mounts::pin(mount as usize)?;
                let (parent, _) = crate::fs::ufs::path::parent(mount, directory).map_err(|errno| Errno(errno as i32))?;
                node = Node::User(mount, parent);
                if round.closes(node) {
                    return Ok(false);
                }
                continue;
            }
            Node::Fs(mount, ino) if ino == mount.root_inode() => attached(mount.0),
            Node::Fs(mount, ino) => {
                let held = mounts::filesystem(mount.0)?.open(ino)?;
                let parent = match crate::fs::vfs::names::removed_from(&held)? {
                    Some((parent, _)) => parent.ino,
                    None => held.filesystem.parent(ino)?,
                };
                // The top of a filesystem, for a directory that is outside its bind mount.
                (parent != ino).then_some(Node::Fs(mount, parent))
            }
            Node::Virtual(Some((id, _))) => attached(id),
            Node::Virtual(None) | Node::Object(_) => None,
        };
        let Some(above) = above else { return Ok(false) };
        node = above;
        if round.closes(node) {
            return Ok(false);
        }
    }
}
