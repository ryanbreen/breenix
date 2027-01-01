//! The capabilities of a file (capabilities(7), "File capabilities"): its attribute
//! `security.capability`, which an exec reads and which whoever changes the contents or
//! the owner takes away first. What Linux takes it away for is from a probe of 6.12: a
//! write of a byte or more, a truncation or an allocation, and a change of the owner even
//! to the same one, by root too. Here a shared writable mapping counts as a write, since
//! a store through one cannot be seen.
//!
//! Most files have none, and each write asks. So the opens of a file share the knowledge
//! that it has none (`Known`).
use super::{NodeKind, VNode, Xattr};
use crate::fs::errno::Errno;
use crate::fs::permissions::{Credentials, Kuid};
use crate::process::capability::FileCapabilities;
use crate::syscall::errno::{EINVAL, EOPNOTSUPP, EOVERFLOW};
use core::sync::atomic::{AtomicU32, Ordering};

pub const NAME: &[u8] = b"security.capability";

/// What the opens of a file know: in the lowest bit that it has no capabilities, and above
/// how often they were set or removed.
pub struct Known(AtomicU32);

const NONE: u32 = 1;

impl Known {
    pub const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    /// The file was made just now.
    pub fn made(&self) {
        self.0.fetch_or(NONE, Ordering::AcqRel);
    }

    /// Someone sets or removes them, before and after the change.
    pub fn changes(&self) {
        let _ = self.0.fetch_update(Ordering::AcqRel, Ordering::Acquire, |was| Some((was & !NONE).wrapping_add(2)));
    }
}

/// The length of the attribute of `node`, whose bytes come into `value` unless that is
/// empty, or None without one.
fn read(node: &VNode, value: &mut [u8]) -> Result<Option<usize>, Errno> {
    let known = &node.size.capabilities.0;
    let was = known.load(Ordering::Acquire);
    if was & NONE != 0 {
        return Ok(None);
    }
    match node.filesystem.xattr_as(node.ino, Xattr::Get { name: NAME, value }, None) {
        Ok(length) => Ok(Some(length)),
        Err(Errno(super::xattr::ENODATA | EOPNOTSUPP)) => {
            // Unless someone set it meanwhile.
            let _ = known.compare_exchange(was, was | NONE, Ordering::AcqRel, Ordering::Relaxed);
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// What the program `node` gives an exec by `cred`. An attribute that cannot be read or
/// has another form gives nothing, and neither does one that is for another user namespace
/// than that of `cred` or one above it.
pub fn of(node: &VNode, cred: &Credentials) -> Option<FileCapabilities> {
    let mut value = [0; FileCapabilities::LONGEST];
    let length = read(node, &mut value).ok()??;
    let found = FileCapabilities::parse(value.get(..length)?)?;
    cred.user_ns.is_root_from_above(Kuid::stored(found.root)).then_some(found)
}

/// The contents or the owner of `node` are about to change, by whomever.
pub fn end(node: &VNode) -> Result<(), Errno> {
    if node.size.capabilities.0.load(Ordering::Acquire) & NONE != 0 {
        return Ok(());
    }
    end_read(node)
}

#[cold]
fn end_read(node: &VNode) -> Result<(), Errno> {
    if read(node, &mut [])?.is_none() || node.filesystem.getattr(node.ino)?.kind != NodeKind::Regular {
        return Ok(());
    }
    match node.filesystem.xattr_as(node.ino, Xattr::Remove { name: NAME }, None) {
        Ok(_) | Err(Errno(super::xattr::ENODATA)) => {}
        Err(error) => return Err(error),
    }
    node.size.capabilities.changes();
    Ok(())
}

/// The value to store for `value`, which `cred` sets: one of a created user namespace is
/// for that one, whose user 0 it names (capabilities(7), "Namespaced file capabilities").
pub fn stored(value: &[u8], cred: &Credentials, out: &mut [u8; FileCapabilities::LONGEST]) -> Result<usize, Errno> {
    let mut file = FileCapabilities::parse(value).ok_or(Errno(EINVAL))?;
    file.root = cred.user_ns.user(file.root).ok_or(Errno(EINVAL))?.number();
    Ok(file.encode(out))
}

/// The value that `cred` reads for the stored `value`. What is for user 0 there reads
/// as if it were for all, and EOVERFLOW says that it is for a user without an ID there.
pub fn read_as(value: &[u8], cred: &Credentials, out: &mut [u8; FileCapabilities::LONGEST]) -> Result<usize, Errno> {
    let mut file = FileCapabilities::parse(value).ok_or(Errno(EINVAL))?;
    let root = Kuid::stored(file.root);
    if root != Kuid::ROOT {
        if !cred.user_ns.has_user(root) {
            return Err(Errno(EOVERFLOW));
        }
        file.root = cred.user_ns.uid(root);
    }
    Ok(file.encode(out))
}
