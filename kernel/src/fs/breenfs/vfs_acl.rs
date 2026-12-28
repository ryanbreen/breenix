//! POSIX ACLs on BreenFS (acl(5)): the `system.posix_acl_access` and
//! `system.posix_acl_default` xattrs and the inode's ACL markers, which
//! change together, in one mutation.
//!
//! The markers (`format::Inode::acl`) let a check know, from the inode alone,
//! whether it needs to read an ACL. The mode keeps the entries that
//! correspond to the permission bits (`attrs::posix_acl`): a stored access ACL
//! has its USER_OBJ, MASK and OTHER replaced from the mode when it is read.
use super::*;
use crate::fs::attrs::posix_acl::{self, Acl};

/// What one ACL edit stores: an attribute's new value or its removal.
enum Stored {
    Keep,
    Store(Vec<u8>),
    Delete,
}

/// An ACL edit's result for the inode: its permission and special bits, its
/// markers, and the two attributes.
struct Plan {
    mode: u32,
    acl: u32,
    access: Stored,
    default: Stored,
}

const ACCESS: u32 = posix_acl::ACCESS as u32;
const DEFAULT: u32 = posix_acl::DEFAULT as u32;

impl<W: Wait + 'static> BreenFs<W> {
    /// setxattr(2) or removexattr(2) of an ACL name: an absent `value` removes.
    /// The caller has entered the freeze gate. acl_set_file(3) and
    /// acl_delete_def_file(3) give the errors: EINVAL for a value that is not
    /// a valid ACL and for a default ACL on what is not a directory, EOPNOTSUPP
    /// for a symbolic link, EPERM for a caller who is neither the owner nor
    /// root (`vfs::xattr::check`).
    pub(super) fn set_acl_xattr(
        &self,
        ino: u64,
        name: &[u8],
        value: Option<&[u8]>,
        mode: XattrSet,
        cred: Option<&Credentials>,
    ) -> Result<usize, Errno> {
        let default = name == posix_acl::DEFAULT_NAME;
        // Decode outside the mount lock; a value without entries parses empty.
        let parsed = value.map(Acl::parse).transpose().map_err(Errno)?;
        // A `system.` attribute is one record (`ops::XATTR_PART` value bytes,
        // 511 entries); a longer ACL cannot be stored, which acl_set_file(3)
        // reports as ENOSPC: the file "cannot be extended".
        if value.is_some_and(|value| value.len() > ops::XATTR_PART) {
            return Err(Errno(ENOSPC));
        }
        let op = match value {
            Some(value) => Xattr::Set { name, value, mode },
            None => Xattr::Remove { name },
        };
        self.edit_acls(ino, |state, inode, attrs| {
            xattr::check(&op, attrs.attrs, None, cred)?;
            if attrs.kind == NodeKind::Symlink {
                return Err(Errno(EOPNOTSUPP));
            }
            if default && attrs.kind != NodeKind::Directory {
                return Err(Errno(EINVAL));
            }
            let bit = if default { DEFAULT } else { ACCESS };
            let present = inode.acl & bit != 0;
            match (mode, value.is_some()) {
                (XattrSet::Create, true) if present => return Err(Errno(EEXIST)),
                (XattrSet::Replace, true) if !present => return Err(Errno(ENODATA)),
                (_, false) if !present => return Err(Errno(ENODATA)),
                _ => (),
            }
            let mut plan = Plan { mode: inode.mode, acl: inode.acl, access: Stored::Keep, default: Stored::Keep };
            let removal = if present { Stored::Delete } else { Stored::Keep };
            match (&parsed, default) {
                // acl(5): an empty default ACL removes the default ACL.
                (Some(None), true) | (None, true) => {
                    plan.default = removal;
                    plan.acl &= !DEFAULT;
                }
                (Some(Some(acl)), true) => {
                    plan.default = Stored::Store(acl.encode().map_err(Errno)?);
                    plan.acl |= DEFAULT;
                }
                // An access ACL must have its three base entries.
                (Some(None), false) => return Err(Errno(EINVAL)),
                (Some(Some(acl)), false) => {
                    plan.mode = with_bits(inode.mode, acl.mode_bits());
                    if acl.is_minimal() {
                        plan.access = removal;
                        plan.acl &= !ACCESS;
                    } else {
                        plan.access = Stored::Store(acl.encode().map_err(Errno)?);
                        plan.acl |= ACCESS;
                    }
                }
                // Removing the access ACL leaves the base entries. The group
                // keeps what it had, ACL_GROUP_OBJ within the mask (now the
                // group bits), as after Linux's setfacl(1) -b. A user or group
                // that a named entry refused more falls to the base entries,
                // as there: the owner removed that entry.
                (None, false) => {
                    let result = state.files.files.xattr_value::<ops::Error>(ino, posix_acl::ACCESS_NAME);
                    let stored = decode(state.observed(result)?)?.ok_or(Errno(EIO))?;
                    plan.mode = inode.mode & (!0o070 | stored.group_obj() << 3);
                    plan.access = Stored::Delete;
                    plan.acl &= !ACCESS;
                }
            }
            // As chmod(2) does: a caller without CAP_FSETID and not in the file's
            // group cannot leave it set-group-ID.
            if let Some(cred) = cred {
                if plan.mode != inode.mode && !cred.has(crate::process::capability::FSETID) && !cred.in_group(inode.gid) {
                    plan.mode &= !0o2000;
                }
            }
            Ok(plan)
        })?;
        Ok(0)
    }

    /// acl(5) "OBJECT CREATION AND DEFAULT ACLs", second step: `ino`, just
    /// created in `dir` with `bits` (requested mode and special bits, no
    /// umask) and stored with only its owner's permissions, takes the access
    /// ACL `dir`'s default ACL gives it and, as a directory, that default ACL
    /// too. Until this lands the object grants no more than its final ACL
    /// will. A directory that has lost its default ACL since leaves the
    /// object as it was created, and so does a change to the object's mode
    /// since its create (a chmod, or a chown's set-ID clear), which this
    /// does not undo.
    pub(super) fn apply_inherited_acls(&self, dir: u64, ino: u64, bits: u32) -> Result<(), Errno> {
        let Some((_, inherited)) = self.stored_acl(dir, true)? else {
            return Ok(());
        };
        let (perms, access) = inherited.inherited(bits & 0o777).map_err(Errno)?;
        let access = access.map(|acl| acl.encode()).transpose().map_err(Errno)?;
        let default = inherited.encode().map_err(Errno)?;
        self.edit_acls(ino, |_, inode, attrs| {
            let created = inode.mode & 0o7777 == bits & 0o7700;
            if attrs.kind == NodeKind::Symlink || !created {
                return Ok(Plan { mode: inode.mode, acl: inode.acl, access: Stored::Keep, default: Stored::Keep });
            }
            let mut plan = Plan {
                mode: with_bits(inode.mode & !0o7000 | bits & 0o7000, perms),
                acl: inode.acl & !(ACCESS | DEFAULT),
                access: if inode.acl & ACCESS != 0 { Stored::Delete } else { Stored::Keep },
                default: if inode.acl & DEFAULT != 0 { Stored::Delete } else { Stored::Keep },
            };
            if let Some(value) = &access {
                plan.access = Stored::Store(copied(value)?);
                plan.acl |= ACCESS;
            }
            if attrs.kind == NodeKind::Directory {
                plan.default = Stored::Store(copied(&default)?);
                plan.acl |= DEFAULT;
            }
            Ok(plan)
        })
    }

    /// The stored ACL of `ino` (the default one with `default`), decoded,
    /// with the attributes of the inode it was read with, under one lock.
    pub(super) fn stored_acl(&self, ino: u64, default: bool) -> Result<Option<(InodeAttrs, Acl)>, Errno> {
        let name = if default { posix_acl::DEFAULT_NAME } else { posix_acl::ACCESS_NAME };
        let read = self.passes(&mut metadata(|_: &Self, state: &mut MountState<W>| {
            let inode = state.inode(ino)?;
            if inode.acl & if default { DEFAULT } else { ACCESS } == 0 {
                return Ok(None);
            }
            let result = state.files.files.xattr_value::<ops::Error>(ino, name);
            let bytes = state.observed(result)?;
            Ok(Some((attributes(ino, inode)?.attrs, bytes)))
        }))?;
        let Some((attrs, bytes)) = read else {
            return Ok(None);
        };
        Ok(decode(bytes)?.map(|acl| (attrs, acl)))
    }

    /// One locked mutation of `ino`'s ACL markers, mode and ACL attributes,
    /// as `plan` decides from the inode and its attributes. The attributes
    /// and the inode are edited in one mutation, so one generation holds both:
    /// an edit that fails after its first change poisons the open
    /// transaction (`ops::Files::poison_if_changed`), which fails the mount
    /// rather than publish a mode and an ACL that disagree. An edit that only
    /// removes reserves as removexattr(2) does, settling on a full volume.
    fn edit_acls(
        &self,
        ino: u64,
        mut plan: impl FnMut(&mut MountState<W>, &Inode, NodeAttrs) -> Result<Plan, Errno>,
    ) -> Result<(), Errno> {
        let _operation = self.inner.costs.span(CostOp::Xattr, CostPhase::Operation);
        let _mutation = i7::exception("mutation");
        let lock = || self.mutation_admission_lock(CostOp::Xattr);
        let (_exact, state) = self.exact_mutation_lock(CostOp::Xattr, lock)?;
        if state.committer.is_none() {
            return Err(Errno(EROFS));
        }
        let mut decided = None;
        let (mut state, grant) = self.reserve_with_pressure(CostOp::Xattr, state, lock, |state| {
            state.writable()?;
            let inode = state.inode(ino)?;
            let decision = plan(state, &inode, attributes(ino, inode)?)?;
            state.root_change(ino, &self.inner.root_frozen)?;
            let mut edits = 1;
            for (stored, name) in [(&decision.access, posix_acl::ACCESS_NAME), (&decision.default, posix_acl::DEFAULT_NAME)] {
                let old = match stored {
                    Stored::Keep => continue,
                    _ => {
                        let result = state.files.files.xattr_value::<ops::Error>(ino, name);
                        state.observed(result)?.map_or(0, |bytes| bytes.len())
                    }
                };
                let new = match stored { Stored::Store(value) => value.len(), _ => 0 };
                edits += ops::xattr_edits_for(old, new);
            }
            let removal = !matches!(decision.access, Stored::Store(_)) && !matches!(decision.default, Stored::Store(_));
            let operation = if removal { Operation::RemoveXattr } else { Operation::Allocate };
            let estimated = state.reserve_metadata(&[ino], edits, false, false, operation);
            if removal && state.release_settles(Operation::RemoveXattr, &estimated) {
                let bound = self.inner.mounted_root.device.reuse_bound();
                state.settle_release(Operation::RemoveXattr, bound, |files| {
                    let at = now();
                    for (stored, name) in decision.edits() {
                        files.xattr(ino, name, stored, at)?;
                    }
                    let mut inode = files.inode(ino)?;
                    decision.apply(&mut inode, at);
                    files.put_inode(ino, inode)
                })?;
                decided = Some(decision);
                return Ok(None);
            }
            decided = Some(decision);
            Ok(Some(estimated?))
        })?;
        let decision = decided.ok_or(Errno(EIO))?;
        let _edit = self.inner.costs.span(CostOp::Xattr, CostPhase::Edit);
        let Some(grant) = grant else {
            state.edited(&[ino], Ok(()))?;
            return Ok(());
        };
        let at = now();
        let before = state.files.files.changes();
        let result = (|| -> Result<(), ops::Error> {
            for (stored, name) in decision.edits() {
                state.files.xattr(ino, name, stored, at)?;
            }
            let mut inode = state.files.inode(ino)?;
            decision.apply(&mut inode, at);
            state.files.put_inode(ino, inode)
        })();
        if result.is_err() {
            state.files.files.poison_if_changed(before);
        }
        state.finish_metadata(&[ino], grant, result)
    }
}

impl Plan {
    /// The attribute edits: each name the plan changes, with its new value,
    /// or without one to remove it.
    fn edits(&self) -> impl Iterator<Item = (Option<&[u8]>, &'static [u8])> {
        [(&self.access, posix_acl::ACCESS_NAME), (&self.default, posix_acl::DEFAULT_NAME)]
            .into_iter()
            .filter_map(|(stored, name)| match stored {
                Stored::Keep => None,
                Stored::Store(value) => Some((Some(&value[..]), name)),
                Stored::Delete => Some((None, name)),
            })
    }

    fn apply(&self, inode: &mut Inode, at: Time) {
        inode.mode = self.mode;
        inode.acl = self.acl;
        inode.ctime = at;
    }
}

fn copied(bytes: &[u8]) -> Result<Vec<u8>, Errno> {
    let mut out = Vec::new();
    out.try_reserve_exact(bytes.len()).map_err(|_| Errno(ENOMEM))?;
    out.extend_from_slice(bytes);
    Ok(out)
}

/// `mode` with its permission bits replaced by `bits`.
fn with_bits(mode: u32, bits: u32) -> u32 {
    (mode & !0o777) | (bits & 0o777)
}

/// A stored value decoded. A stored value that is not a valid ACL is
/// corruption: EIO.
pub(super) fn decode(bytes: Option<Vec<u8>>) -> Result<Option<Acl>, Errno> {
    match bytes {
        None => Ok(None),
        Some(bytes) => Acl::parse(&bytes).map_err(|_| Errno(EIO)),
    }
}

/// The access ACL a check by `cred` of a file with `attrs` needs, if any:
/// one marked, for a caller who is not the owner and lacks CAP_DAC_OVERRIDE.
pub(super) fn needs_access(attrs: InodeAttrs, cred: Option<&Credentials>) -> bool {
    attrs.has_access_acl() && cred.is_some_and(|cred| !cred.has(crate::process::capability::DAC_OVERRIDE) && cred.euid != attrs.uid)
}

/// getxattr(2) of an ACL name on an inode: ENODATA without one; the
/// access ACL with its mode-owned entries taken from the mode.
pub(super) fn read_acl<S: super::super::btree::NodeStore, E: From<ops::Error>>(
    files: &Files<'_, S>,
    ino: u64,
    attrs: InodeAttrs,
    name: &[u8],
) -> Result<Vec<u8>, E> {
    let default = name == posix_acl::DEFAULT_NAME;
    if attrs.acl & if default { posix_acl::DEFAULT } else { posix_acl::ACCESS } == 0 {
        return Err(ops::Error::ENODATA.into());
    }
    let bytes = files.xattr_value::<E>(ino, name)?.ok_or(ops::Error::EIO)?;
    if default {
        return Ok(bytes);
    }
    let mut acl = Acl::parse(&bytes).ok().flatten().ok_or(ops::Error::EIO)?;
    acl.set_mode(attrs.mode);
    acl.encode().map_err(|_| ops::Error::ENOMEM.into())
}
