//! Byte operations for pathname resolution. Directory identity and custody
//! arrive with the caller's frames; these operations never look up a node.
use crate::syscall::errno::{EINVAL, ENAMETOOLONG};
use alloc::{borrow::Cow, string::String, vec::Vec};

pub use crate::fs::vfs::names::PATH_MAX;
/// Longest name one pathname component may have.
pub const NAME_MAX: usize = 255;

pub(super) struct Frame<'a, Node, Pin> {
    /// Empty for a directory that the walk started in, which it has no name of.
    pub(super) name: Cow<'a, [u8]>,
    pub(super) node: Node,
    pub(super) pin: Pin,
}

pub(super) fn copy_bytes(bytes: &[u8]) -> Result<Vec<u8>, u64> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(bytes.len()).map_err(|_| 12u64)?;
    copy.extend_from_slice(bytes);
    Ok(copy)
}

/// `text` without the slashes before it and after it.
fn trimmed(mut text: &[u8]) -> &[u8] {
    while let [b'/', rest @ ..] = text {
        text = rest;
    }
    while let [rest @ .., b'/'] = text {
        text = rest;
    }
    text
}

/// The first name of `text`, which is `trimmed`, and what follows it, so too.
fn first_name(text: &[u8]) -> (&[u8], &[u8]) {
    match text.iter().position(|byte| *byte == b'/') {
        Some(end) => (&text[..end], trimmed(&text[end..])),
        None => (text, &[]),
    }
}

/// What a walk still has to look up: what is left of the pathname that the call
/// gave, and before it what is left of the links that the walk followed, the last
/// link first. They are never put together, so only the pathname given has a limit.
pub(super) struct Pending<'a> {
    path: &'a [u8],
    /// Each target, and where its rest starts. None is at its end.
    links: Vec<(Vec<u8>, usize)>,
}

impl<'a> Pending<'a> {
    pub(super) fn new(path: &'a [u8]) -> Self {
        Self { path: trimmed(path), links: Vec::new() }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.path.is_empty() && self.links.is_empty()
    }

    /// Look the names of `target`, which a link leads to, up before the others.
    pub(super) fn follow(&mut self, mut target: Vec<u8>) -> Result<(), u64> {
        let length = target.iter().rposition(|byte| *byte != b'/').map_or(0, |last| last + 1);
        target.truncate(length);
        if let Some(start) = target.iter().position(|byte| *byte != b'/') {
            self.links.try_reserve(1).map_err(|_| 12u64)?;
            self.links.push((target, start));
        }
        Ok(())
    }

    /// The next name. One of the pathname given is not copied.
    pub(super) fn pop(&mut self) -> Result<Option<Cow<'a, [u8]>>, u64> {
        let Some((target, start)) = self.links.last_mut() else {
            let (name, rest) = first_name(self.path);
            self.path = rest;
            return Ok((!name.is_empty()).then_some(Cow::Borrowed(name)));
        };
        let (name, rest) = first_name(&target[*start..]);
        let name = copy_bytes(name)?;
        if rest.is_empty() {
            self.links.pop();
        } else {
            *start = target.len() - rest.len();
        }
        Ok(Some(Cow::Owned(name)))
    }

    /// The name that is left, if it is the only one.
    pub(super) fn only(&self) -> Option<&[u8]> {
        let rest = match self.links.as_slice() {
            [] => self.path,
            [(target, start)] if self.path.is_empty() => &target[*start..],
            _ => return None,
        };
        (!rest.is_empty() && !rest.contains(&b'/')).then_some(rest)
    }
}

/// A whole pathname, for a call that must give one. It is put together from its
/// last name up, and is ENAMETOOLONG as soon as it is longer than a program can
/// be given.
#[derive(Default)]
pub(super) struct Names {
    /// Backwards, so that each name is one append.
    text: Vec<u8>,
}

impl Names {
    /// Put `name` before the names that are there.
    pub(super) fn push(&mut self, name: &[u8]) -> Result<(), u64> {
        if self.text.len() + name.len() + 1 >= PATH_MAX {
            return Err(ENAMETOOLONG as u64);
        }
        self.text.try_reserve(name.len() + 1).map_err(|_| 12u64)?;
        self.text.extend(name.iter().rev());
        self.text.push(b'/');
        Ok(())
    }

    /// The pathname, which is absolute.
    pub(super) fn path(mut self) -> Result<Vec<u8>, u64> {
        if self.text.is_empty() {
            return copy_bytes(b"/");
        }
        self.text.reverse();
        Ok(self.text)
    }
}

/// What a walk found, as the text interface holds it: a name, or the pathname
/// of an entry of a virtual filesystem. A link, a symlink or procfs's `exe`, can
/// lead a UTF-8 pathname to a name that is not. A caller acting on the inode the
/// walk found uses it only to show it and to match devfs and procfs names, so its
/// bytes that are not UTF-8 read as U+FFFD; a caller acting on the final entry by
/// name (`by_name`) needs that name exactly, and the text interface cannot give
/// it: EINVAL, as for a pathname that is not UTF-8.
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
