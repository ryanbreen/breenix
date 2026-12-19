//! Depth-first traversal, one operand per call. Children are ordered by raw
//! path bytes. Enter precedes the children, Leave follows them (also on a
//! directory read error). Leaves, skipped directories and lookup errors are
//! single events. Only active ancestors participate in cycle detection.
//! Callers choose how to report errors and whether to act on links or targets.
//! This path-based enumeration does not protect mutations against renames.
#![forbid(unsafe_code)]
use std::{
    collections::HashSet,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
mod pattern;
pub use pattern::{matches, matches_bytes, matches_path_suffix, matches_with_case};

/// A name can be replaced between lookup and open. Check the handle before use.
pub fn verify_directory(dir: &fs::File, expected: (u64, u64)) -> io::Result<()> {
    let found = dir.metadata()?;
    if (found.dev(), found.ino()) == expected {
        Ok(())
    } else {
        Err(io::Error::other("directory changed during traversal"))
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum Follow {
    /// -P
    #[default]
    Physical,
    /// -H
    Arguments,
    /// -L
    Logical,
}
#[derive(Default, Clone, Copy)]
pub struct Options {
    pub follow: Follow,
    pub one_file_system: bool,
    pub preserve_root: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Node {
    pub dev: u64,
    pub ino: u64,
    pub directory: bool,
    pub symlink: bool,
}
impl Node {
    fn id(self) -> (u64, u64) {
        (self.dev, self.ino)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Event {
    Enter,
    Leave,
    Leaf(Node),
    Cycle,
    Boundary,
    Protected,
}

pub trait FileSystem {
    fn stat(&self, path: &Path, follow: bool) -> io::Result<Node>;
    /// Immediate child paths joined to the parent, excluding dot and dot-dot.
    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>>;
}
pub struct Disk;
impl FileSystem for Disk {
    fn stat(&self, path: &Path, follow: bool) -> io::Result<Node> {
        let meta = if follow {
            fs::metadata(path)?
        } else {
            fs::symlink_metadata(path)?
        };
        Ok(Node {
            dev: meta.dev(),
            ino: meta.ino(),
            directory: meta.is_dir(),
            symlink: meta.is_symlink(),
        })
    }
    fn children(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        fs::read_dir(path)?
            .map(|entry| entry.map(|e| e.path()))
            .collect()
    }
}

enum Step {
    Visit(PathBuf),
    Finish(PathBuf, (u64, u64)),
}

/// A failed root lookup with preservation enabled aborts before the first visit.
/// Followed dangling links yield a lookup error. A mount boundary is reported
/// without descent, relative to the device of the resolved operand.
pub fn walk(
    fs: &impl FileSystem,
    start: &Path,
    options: Options,
    mut visit: impl FnMut(&Path, io::Result<Event>),
) {
    let protected = if options.preserve_root {
        match fs.stat(Path::new("/"), true) {
            Ok(n) => Some(n.id()),
            Err(e) => {
                visit(Path::new("/"), Err(e));
                return;
            }
        }
    } else {
        None
    };
    let mut ancestors = HashSet::new();
    let mut device = None;
    let mut stack = vec![Step::Visit(start.to_owned())];
    while let Some(step) = stack.pop() {
        let path = match step {
            Step::Finish(path, id) => {
                ancestors.remove(&id);
                visit(&path, Ok(Event::Leave));
                continue;
            }
            Step::Visit(path) => path,
        };
        let follow = options.follow == Follow::Logical
            || (options.follow == Follow::Arguments && device.is_none());
        let node = match fs.stat(&path, follow) {
            Ok(node) => node,
            Err(e) => {
                visit(&path, Err(e));
                continue;
            }
        };
        let root_dev = *device.get_or_insert(node.dev);
        let event = if Some(node.id()) == protected {
            Event::Protected
        } else if options.one_file_system && node.dev != root_dev {
            Event::Boundary
        } else if !node.directory {
            Event::Leaf(node)
        } else if !ancestors.insert(node.id()) {
            Event::Cycle
        } else {
            Event::Enter
        };
        visit(&path, Ok(event));
        if event == Event::Enter {
            let children = fs.children(&path);
            stack.push(Step::Finish(path.clone(), node.id()));
            match children {
                Ok(mut entries) => {
                    entries.sort_unstable_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
                    stack.extend(entries.into_iter().rev().map(Step::Visit));
                }
                Err(e) => visit(&path, Err(e)),
            }
        }
    }
}

#[test]
fn glob_on_native_paths() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let name = OsStr::from_bytes(b"a\xff\xfe");
    assert!(matches(OsStr::from_bytes(b"a?\xfe"), name));
    assert!(!matches("a?�", name));
}
