//! The extended attributes (xattr(7)) and the access control lists (acl(5)) of a file.
//!
//! An attribute stays in the kernel's memory until it or its file is removed, and who
//! may write a file may give it many. So their bytes count against the inodes that the
//! filesystem may have (nr_inodes=), a kilobyte of them as one, which is about what a
//! Linux 6.12 guest charges.
//!
//! A list is the attribute that getxattr(2) gives, and the mode has the entries that are
//! the permission bits (`attrs::posix_acl`), so chmod(2) changes no list.
use super::*;
use crate::fs::{
    attrs::posix_acl::{self, Acl},
    permissions::Credentials,
    vfs::{acl, xattr, Xattr, XattrSet},
};

/// What an attribute takes besides the bytes of its name and its value.
const OVERHEAD: u64 = 64;
/// The bytes that count as one inode.
const PER_INODE: u64 = 1024;

struct Attribute {
    name: Vec<u8>,
    value: Vec<u8>,
}

/// Those of one file.
#[derive(Default)]
pub(super) struct Attributes {
    all: Vec<Attribute>,
    /// `InodeAttrs::acl`: the lists among them.
    pub acl: u8,
}

fn cost(name: &[u8], value: &[u8]) -> u64 {
    OVERHEAD + name.len() as u64 + value.len() as u64
}

impl Attributes {
    fn get(&self, name: &[u8]) -> Option<&[u8]> {
        self.all.iter().find(|one| one.name == name).map(|one| &one.value[..])
    }

    pub fn cost(&self) -> u64 {
        self.all.iter().map(|one| cost(&one.name, &one.value)).sum()
    }
}

impl Node {
    /// The access list, or the `default` one.
    fn list(&self, default: bool) -> Result<Option<Acl>, Errno> {
        let name = if default { posix_acl::DEFAULT_NAME } else { posix_acl::ACCESS_NAME };
        let Some(value) = self.attributes.get(name) else { return Ok(None) };
        let mut list = Acl::parse(value).map_err(Errno)?.ok_or(Errno(EIO))?;
        if !default {
            list.set_mode(self.mode);
        }
        Ok(Some(list))
    }

    /// The list that `xattr::check` needs for `cred`.
    fn needed(&self, attrs: InodeAttrs, cred: Option<&Credentials>) -> Result<Option<Acl>, Errno> {
        match cred {
            Some(cred) if acl::needed(attrs, cred) => self.list(false),
            _ => Ok(None),
        }
    }
}

impl State {
    /// The inodes that the files and their attributes take.
    pub(super) fn inodes(&self) -> u64 {
        self.used_inodes + self.attribute_bytes.div_ceil(PER_INODE)
    }

    /// Give inode `ino` the attribute `name` with `value`, or take it away. On an error
    /// nothing has changed.
    fn store(&mut self, ino: u64, name: &[u8], value: Option<Vec<u8>>) -> Result<(), Errno> {
        let limit = if self.max_inodes == 0 { self.ram } else { self.max_inodes };
        let (used, bytes) = (self.used_inodes, self.attribute_bytes);
        let node = self.node_mut(ino)?;
        let at = node.attributes.all.iter().position(|one| one.name == name);
        let was = at.map_or(0, |at| cost(name, &node.attributes.all[at].value));
        let now = value.as_ref().map_or(0, |value| cost(name, value));
        let bytes = bytes - was + now;
        if now > was && used + bytes.div_ceil(PER_INODE) > limit {
            return Err(Errno(ENOSPC));
        }
        let mark = match name {
            posix_acl::ACCESS_NAME => posix_acl::ACCESS,
            posix_acl::DEFAULT_NAME => posix_acl::DEFAULT,
            _ => 0,
        };
        let (all, acl) = (&mut node.attributes.all, &mut node.attributes.acl);
        match (at, value) {
            (Some(at), Some(value)) => all[at].value = value,
            (None, Some(value)) => {
                let name = owned(name)?;
                all.try_reserve(1).map_err(no_memory)?;
                all.push(Attribute { name, value });
                *acl |= mark;
            }
            (Some(at), None) => {
                all.remove(at);
                *acl &= !mark;
            }
            (None, None) => {}
        }
        self.attribute_bytes = bytes;
        Ok(())
    }
}

impl Tmpfs {
    pub(super) fn attribute(&self, ino: u64, op: Xattr<'_>, cred: Option<&Credentials>) -> Result<usize, Errno> {
        let (name, value, set) = match op {
            Xattr::Set { name, value, mode } => (name, Some(value), mode),
            Xattr::Remove { name } => (name, None, XattrSet::Replace),
            _ => return self.read_attribute(ino, op, cred),
        };
        let list = xattr::is_acl(name);
        let parsed = value.filter(|_| list).map(Acl::parse).transpose().map_err(Errno)?;
        let mut state = self.change();
        let node = state.node(ino)?;
        let attrs = node.attrs(ino).attrs;
        xattr::check(&op, attrs, node.needed(attrs, cred)?.as_ref(), cred)?;
        self.writable()?;
        let mut mode = attrs.mode;
        if list {
            let default = name == posix_acl::DEFAULT_NAME;
            let change = acl::change(default, parsed.as_ref(), set, attrs, cred, || {
                Ok(node.list(false)?.ok_or(Errno(EIO))?.group_obj())
            })?;
            match change.stored {
                acl::Stored::Keep if value.is_none() => return Ok(0),
                acl::Stored::Keep => {}
                acl::Stored::Delete => state.store(ino, name, None)?,
                acl::Stored::Store(list) => state.store(ino, name, Some(list.encode().map_err(Errno)?))?,
            }
            mode = change.mode;
        } else {
            match (set, node.attributes.get(name).is_some()) {
                (XattrSet::Create, true) => return Err(Errno(EEXIST)),
                (XattrSet::Replace, false) => return Err(Errno(xattr::ENODATA)),
                _ => state.store(ino, name, value.map(owned).transpose()?)?,
            }
        }
        let node = state.node_mut(ino)?;
        node.mode = mode & 0o7777;
        node.changed(false);
        Ok(0)
    }

    fn read_attribute(&self, ino: u64, op: Xattr<'_>, cred: Option<&Credentials>) -> Result<usize, Errno> {
        let state = self.state.read();
        let node = state.node(ino)?;
        let attrs = node.attrs(ino).attrs;
        xattr::check(&op, attrs, node.needed(attrs, cred)?.as_ref(), cred)?;
        let name = match op {
            Xattr::Get { name, .. } => name,
            _ => {
                let mut names = Vec::new();
                for one in node.attributes.all.iter().filter(|one| xattr::visible(&one.name, cred)) {
                    names.try_reserve(one.name.len() + 1).map_err(no_memory)?;
                    names.extend_from_slice(&one.name);
                    names.push(0);
                }
                return xattr::copy(op, &names);
            }
        };
        if xattr::is_acl(name) {
            let list = node.list(name == posix_acl::DEFAULT_NAME)?.ok_or(Errno(xattr::ENODATA))?;
            return xattr::copy(op, &list.encode().map_err(Errno)?);
        }
        xattr::copy(op, node.attributes.get(name).ok_or(Errno(xattr::ENODATA))?)
    }

    pub(super) fn list(&self, ino: u64, default: bool) -> Result<Option<(InodeAttrs, Acl)>, Errno> {
        let state = self.state.read();
        let node = state.node(ino)?;
        Ok(node.list(default)?.map(|list| (node.attrs(ino).attrs, list)))
    }

    /// acl(5), "OBJECT CREATION AND DEFAULT ACLs", for inode `ino`, just made in `dir`
    /// with the mode `bits`.
    pub(super) fn inherit(&self, dir: u64, ino: u64, bits: u32) -> Result<(), Errno> {
        let mut state = self.change();
        self.writable()?;
        let Some(default) = state.node(dir)?.list(true)? else { return Ok(()) };
        let node = state.node(ino)?;
        // Someone else may have changed the mode since the file was made.
        if node.kind == NodeKind::Symlink || node.attributes.acl != 0 || node.mode != bits & 0o7700 {
            return Ok(());
        }
        let directory = node.kind == NodeKind::Directory;
        let (permissions, access) = default.inherited(bits & 0o777).map_err(Errno)?;
        let of_directory = if directory { Some(default.encode().map_err(Errno)?) } else { None };
        if let Some(access) = access {
            state.store(ino, posix_acl::ACCESS_NAME, Some(access.encode().map_err(Errno)?))?;
        }
        if of_directory.is_some() {
            if let Err(error) = state.store(ino, posix_acl::DEFAULT_NAME, of_directory) {
                state.store(ino, posix_acl::ACCESS_NAME, None)?;
                return Err(error);
            }
        }
        let node = state.node_mut(ino)?;
        node.mode = bits & 0o7000 | permissions;
        node.changed(false);
        Ok(())
    }
}
