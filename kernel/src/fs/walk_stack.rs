//! The directories that a walk has come through, from the one that it started in.
//!
//! Nothing above the first one is looked up before a `..` asks for it, so what a walk costs
//! depends on the names it was given, and not on how deep it starts. A walk keeps its last
//! `WINDOW` directories at most; the ones before them are found again in the same way.
use super::namespace_walk::{climb, crossing, entry, is_below, namespace_root, show_names};
use super::path_bytes::Names;
use super::*;
use crate::fs::vfs::names;

/// Directories that are kept before the first half of them is given up.
const WINDOW: usize = 64;

pub(super) struct Stack<'a> {
    /// The first one has no name when it is not in the root of the namespace, as far as the
    /// walk knows. An empty stack is at that root. What is above a directory of a virtual
    /// filesystem is always here, up to where that is mounted.
    pub(super) frames: Vec<Frame<'a>>,
    /// The mount namespace of the directories.
    pub(super) space: usize,
}

impl<'a> Stack<'a> {
    /// A walk that starts at `dir`, of a process of mount namespace `space`.
    pub(super) fn of(
        dir: &WorkingDir, space: usize, space_of: impl Fn(usize) -> Option<usize>,
    ) -> Result<Self, u64> {
        let node = match dir {
            WorkingDir::Root => return Ok(Self { frames: Vec::new(), space }),
            WorkingDir::Virtual { mount, path } => return Self::of_virtual(*mount, path),
            WorkingDir::User { mount, node, .. } => Node::User(*mount, *node),
            WorkingDir::Fs { mount, dir } => Node::Fs(*mount, dir.ino),
        };
        let pin = if let WorkingDir::Fs { dir, .. } = dir { Some(dir.clone()) } else { None };
        let space = dir.mount().and_then(space_of).ok_or(ENOENT as u64)?;
        let mut stack = Self { frames: Vec::new(), space };
        stack.push(Cow::Borrowed(&[]), node, pin)?;
        Ok(stack)
    }

    /// The directory that a virtual filesystem looks up as `path`, below where `mount` shows
    /// that filesystem. Without that mount the directory is in no namespace: its entries are
    /// still found, and `..` above it is not.
    fn of_virtual(mount: Option<usize>, path: &str) -> Result<Self, u64> {
        let split = |own: &'static str| {
            let below = path.strip_prefix(own).filter(|below| below.is_empty() || below.starts_with('/'))?;
            (!own.is_empty()).then_some((own, below))
        };
        let shows = |id: usize| split(mounts::virtual_top(id)?);
        let shown = mount.and_then(|id| Some((shows(id)?, id, mounts::attachment(id)?)));
        let ((own, below), id, space) = match shown {
            Some((names, id, mounts::Attachment::Root(space))) => (names, id, space),
            Some((names, id, mounts::Attachment::On((on, _), _))) => {
                (names, id, mounts::space_of(on).ok_or(ENOENT as u64)?)
            }
            Some((names, id, mounts::Attachment::Inside(inside))) => {
                (names, id, mounts::space_of(inside.on).ok_or(ENOENT as u64)?)
            }
            None => {
                let names = ["/dev", "/proc", "/sys"].into_iter().find_map(split).ok_or(ENOENT as u64)?;
                (names, usize::MAX, usize::MAX)
            }
        };
        let mut stack = Self { frames: Vec::new(), space };
        stack.push(Cow::Borrowed(&[]), Node::Virtual(Some((id, own))), None)?;
        for name in below.split('/').filter(|name| !name.is_empty()) {
            stack.push(Cow::Owned(copy_bytes(name.as_bytes())?), Node::Virtual(None), None)?;
        }
        Ok(stack)
    }

    pub(super) fn copy(&self) -> Result<Self, u64> {
        let mut frames = Vec::new();
        frames.try_reserve_exact(self.frames.len()).map_err(|_| 12u64)?;
        for frame in &self.frames {
            frames.push(Frame {
                name: Cow::Owned(copy_bytes(&frame.name)?), node: frame.node, pin: frame.pin.clone(),
            });
        }
        Ok(Self { frames, space: self.space })
    }

    /// Where the walk is.
    pub(super) fn top(&self, here: &mounts::Here<'_>) -> Node {
        self.frames.last().map_or_else(|| namespace_root(here), |frame| frame.node)
    }

    /// The directory of the last name, if the walk came through it.
    pub(super) fn below(&self, here: &mounts::Here<'_>) -> Option<Node> {
        match self.frames.as_slice() {
            [.., below, _] => Some(below.node),
            [only] if !only.name.is_empty() => Some(namespace_root(here)),
            _ => None,
        }
    }

    /// Step into `name`.
    pub(super) fn push(&mut self, name: Cow<'a, [u8]>, node: Node, pin: Option<Arc<VNode>>) -> Result<(), u64> {
        let half = WINDOW / 2;
        if self.frames.len() >= WINDOW && matches!(self.frames[half].node, Node::Fs(..) | Node::User(..)) {
            self.frames.drain(..half);
            self.frames[0].name = Cow::Borrowed(&[]);
        }
        self.frames.try_reserve(1).map_err(|_| 12u64)?;
        self.frames.push(Frame { name, node, pin });
        Ok(())
    }

    /// Whether the walk is in `root`, the directory that `..` does not leave.
    pub(super) fn is_at(&self, root: &Self, view: &mounts::NamespaceView) -> bool {
        let top = |stack: &Self| stack.top(&mounts::Here::new(view, Some(stack.space)));
        match top(root) {
            Node::Virtual(_) => self.names_from(root).is_some_and(<[_]>::is_empty),
            root => top(self) == root,
        }
    }

    /// The names that lead here from `root`, both being directories of one mounted virtual
    /// filesystem.
    fn names_from(&self, root: &Self) -> Option<&[Frame<'a>]> {
        let ((at, mount, _), (from, other, _)) = (entry(&self.frames)?, entry(&root.frames)?);
        let (names, above) = (&self.frames[at + 1..], &root.frames[from + 1..]);
        (mount == other && names.len() >= above.len()
            && names.iter().zip(above).all(|(name, above)| name.name == above.name))
            .then(|| &names[above.len()..])
    }

    /// ENOENT unless the walk is in the directory `root` or below it.
    pub(super) fn stays_in(&self, root: &Self) -> Result<(), u64> {
        let below = match (root.frames.last().map(|frame| frame.node), self.frames.first()) {
            (None, _) => self.space == root.space,
            (Some(Node::Virtual(_)), _) => self.names_from(root).is_some(),
            (Some(root), Some(first)) => is_below(root, first.node)?,
            (Some(_), None) => false,
        };
        if below { Ok(()) } else { Err(ENOENT as u64) }
    }

    /// Step to the directory above, which the caller has found not to be `root`'s.
    pub(super) fn step_up(&mut self, root: &Self, view: &mounts::NamespaceView) -> Result<(), u64> {
        match self.frames.as_slice() {
            [first] if first.name.is_empty() => {}
            _ => {
                self.frames.pop();
                return Ok(());
            }
        }
        let first = &self.frames[0];
        let parent = match first.node {
            Node::Fs(mount, ino) => above(view, mount, ino, first.pin.as_ref())?,
            Node::User(mount, ufs_abi::payload::ROOT) => Above::Mount(mount as usize),
            Node::User(mount, node) => Above::In(Node::User(mount, crate::fs::ufs::path::parent(mount, node)?.0), None),
            Node::Virtual(Some((id, _))) | Node::Object(id) => Above::Mount(id),
            Node::Virtual(None) => return Err(ENOENT as u64),
        };
        let (node, pin) = match parent {
            Above::In(node, pin) => (node, pin),
            Above::Mount(id) => match mounts::attachment(id).ok_or(ENOENT as u64)? {
                mounts::Attachment::Root(space) => {
                    self.frames.clear();
                    self.space = space;
                    return Ok(());
                }
                mounts::Attachment::On((on, ino), _) => {
                    let covers = |node: &Node| matches!(*node, Node::Fs(mount, ino) if mounts::covers(id, (mount.0, ino)));
                    if root.frames.last().is_some_and(|root| covers(&root.node)) {
                        return Ok(());
                    }
                    (Node::Fs(Mount(on), ino), None)
                }
                mounts::Attachment::Inside(inside) => return self.step_out(inside, root, view),
            },
        };
        // What is mounted on that directory since is where `..` leads, as a name would.
        let here = mounts::Here::new(view, Some(self.space));
        let entered = match node {
            Node::Fs(mount, ino) => crossing(view, || here.enter((mount.0, ino)))?,
            _ => None,
        };
        let (node, pin) = entered.map_or((node, pin), |entered| (entered_node(entered), None));
        if node == namespace_root(&here) {
            self.frames.clear();
        } else {
            self.frames[0] = Frame { name: Cow::Borrowed(&[]), node, pin };
        }
        Ok(())
    }

    /// Step to the directory above the entry of a virtual filesystem that the walk's first
    /// directory is mounted on.
    fn step_out(&mut self, inside: mounts::Inside, root: &Self, view: &mounts::NamespaceView) -> Result<(), u64> {
        let at_root = super::namespace_walk::virtual_mount(&root.frames) == Some(inside.on)
            && super::virtual_text(&root.frames)?.as_deref() == Some(inside.path.as_bytes());
        if at_root {
            return Ok(());
        }
        let above = inside.path.rsplit_once('/').map_or("", |(above, _)| above);
        *self = Self::of_virtual(Some(inside.on), above)?;
        let here = mounts::Here::new(view, Some(self.space));
        if let Some(entered) = crossing(view, || here.enter_inside(inside.on, above.as_bytes()))? {
            if let Some(last) = self.frames.last_mut() {
                last.node = entered_node(entered);
            }
        }
        Ok(())
    }

    /// The pathname that leads here from `root`, or the whole one from the top of the mount
    /// namespace if the walk is not below `root`, and whether it is.
    pub(super) fn path(&self, root: &Self) -> Result<(Vec<u8>, bool), u64> {
        let mut names = Names::default();
        if let Some(below) = self.names_from(root) {
            below.iter().rev().try_for_each(|frame| names.push(&frame.name))?;
            return Ok((names.path()?, true));
        }
        let mut frames = self.frames.as_slice();
        while let [above @ .., Frame { name, node: Node::Virtual(None), .. }] = frames {
            names.push(name)?;
            frames = above;
        }
        let Some(last) = frames.last() else {
            return Ok((names.path()?, root.frames.is_empty() && self.space == root.space));
        };
        let top = climb(last.node, last.pin.clone(), root.frames.last().map(|frame| frame.node), &mut names)?;
        let inside = top.is_none_or(|space| root.frames.is_empty() && space == root.space);
        Ok((names.path()?, inside))
    }

    /// Name processes and threads as the `/proc` they are in shows them.
    pub(super) fn show_names(mut self) -> Result<Self, u64> {
        show_names(&mut self.frames)?;
        Ok(self)
    }
}

enum Above {
    /// This directory.
    In(Node, Option<Arc<VNode>>),
    /// Where this mount is, whose root directory it was.
    Mount(usize),
}

/// What is above directory `ino` of `mount`. A removed one is still below the one that it was
/// removed from. ENOENT for one that a rename took out of what the mount shows.
fn above(view: &mounts::NamespaceView, mount: Mount, ino: u64, pin: Option<&Arc<VNode>>) -> Result<Above, u64> {
    let top = mounts::top_of(mount.0)?;
    if top.ino == ino {
        return Ok(Above::Mount(mount.0));
    }
    let node = match pin {
        Some(node) => node.clone(),
        None => view.filesystem(mount.0)?.open(ino)?,
    };
    let fs = &node.filesystem;
    let mut tries = 0;
    let parent = loop {
        if let Some((parent, _)) = names::removed_from(&node)? {
            break parent;
        }
        let found = fs.parent(ino).and_then(|above| {
            let parent = fs.open(above)?;
            // Read again with the parent held: it was not removed, and its number used for
            // another one, in between.
            Ok((fs.parent(ino)? == above).then_some(parent))
        });
        match found {
            Ok(Some(parent)) => break parent,
            Err(errno) if tries == 16 => return Err(errno.into()),
            Ok(None) if tries == 16 => return Err(ENOENT as u64),
            _ => tries += 1,
        }
    };
    // A rename that takes it away says so before it does (`mounts::leaves_part`), so this is
    // read after the parent.
    if parent.ino == ino
        || mounts::top_of(mount.0)?.strays && !is_below(Node::Fs(mount, top.ino), Node::Fs(mount, parent.ino))?
    {
        return Err(ENOENT as u64);
    }
    Ok(Above::In(Node::Fs(mount, parent.ino), Some(parent)))
}
