//! Credential snapshots and the one POSIX access check.
//!
//! A permission decision on a file goes through `Credentials::may`, which
//! reads only the neutral attributes `{mode, uid, gid, acl}` (`fs::attrs`),
//! whatever filesystem or virtual node they come from, or through `may_acl`
//! with the file's access ACL (acl(5)) when it has one.

pub use super::attrs::{InodeAttrs, Kgid, Kuid, MountFlags};
use crate::process::capability as cap;
use crate::process::user_ns::{holds_over, Holder, Over, UserNs, Writer};
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The error a check gets for a user thread with no process: it has no
/// identity, and is refused rather than checked as anyone.
pub const NO_PROCESS: u64 = 3; // ESRCH

/// The resolve flags of openat2(2).
pub(crate) mod resolve {
    /// Enter no other mount.
    pub(crate) const NO_XDEV: u32 = 1;
    /// Follow no link of /proc that leads to an open file or a directory itself.
    pub(crate) const NO_MAGICLINKS: u32 = 2;
    pub(crate) const NO_SYMLINKS: u32 = 4;
    /// Stay below the directory that the walk starts in.
    pub(crate) const BENEATH: u32 = 8;
    /// Take that directory for the root directory.
    pub(crate) const IN_ROOT: u32 = 0x10;
    /// Do it from what is in memory, or say EAGAIN.
    pub(crate) const CACHED: u32 = 0x20;
}

#[derive(Clone)]
pub struct Credentials {
    /// The user and the group that files go by.
    pub euid: Kuid,
    pub egid: Kgid,
    pub umask: u32,
    /// The mount namespace a pathname is looked up in (`fs::vfs::mount`),
    /// read with the identity, once for a whole walk.
    pub space: usize,
    /// Whether the process has a root directory of its own (chroot(2)), which a
    /// walk then looks up: read with the identity too. Another process's root
    /// is nothing to this one.
    pub chrooted: bool,
    /// How a pathname is walked (`resolve`): 0 but for openat2(2).
    pub resolve: u32,
    /// The user namespace the caller is in, by which its numbers are read.
    pub user_ns: UserNs,
    groups: Arc<Vec<Kgid>>,
    /// The effective user, which the file-system one can stand apart from. It
    /// is whose namespaces the caller owns.
    user: Kuid,
    /// The effective group, by the same difference.
    group: Kgid,
    /// The capabilities the checks go by.
    capabilities: u64,
}

impl Credentials {
    /// The identity kernel threads act with: user and group 0, each
    /// capability, and no mask.
    pub fn kernel() -> Self {
        Self {
            euid: Kuid::ROOT,
            egid: Kgid::ROOT,
            umask: 0,
            space: 0,
            chrooted: false,
            resolve: 0,
            user_ns: UserNs::FIRST,
            groups: Arc::new(Vec::new()),
            user: Kuid::ROOT,
            group: Kgid::ROOT,
            capabilities: cap::ALL,
        }
    }

    /// A user's, without a capability or a supplementary group.
    #[cfg(test)]
    pub fn user(euid: u32, egid: u32) -> Self {
        let (euid, egid) = (Kuid::stored(euid), Kgid::stored(egid));
        Self { euid, egid, user: euid, group: egid, capabilities: 0, ..Self::kernel() }
    }

    /// The calling thread's file-system (or, with `real`, real) user and group,
    /// its supplementary groups and its file creation mask. A kernel thread,
    /// or boot code running before its thread is registered, gets `kernel()`.
    /// A user thread whose process cannot be found fails with `NO_PROCESS`, so it
    /// is not checked as root. The capabilities are the effective set; with `real` they are
    /// the permitted set for real user 0 and none for another (access(2)).
    pub fn current(real: bool) -> Result<Self, u64> {
        let Some(tid) = crate::task::scheduler::current_thread_id() else {
            return Ok(Self::kernel());
        };
        // A suite boot's forcing point stands for the lookup failing.
        if crate::test_control::take(crate::test_control::CRED_ORPHAN, tid).is_none() {
            let guard = crate::process::manager();
            if let Some((_, process)) = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid)) {
                return Ok(Self::of(process, real));
            }
        }
        if crate::task::scheduler::thread_is_user(tid) {
            Err(NO_PROCESS)
        } else {
            Ok(Self::kernel())
        }
    }

    /// `current`, for a caller that already holds its process.
    pub fn of(process: &crate::process::Process, real: bool) -> Self {
        let ids = &process.cred;
        let (umask, chrooted) = process.cwd.umask_and_chrooted();
        Self {
            euid: if real { ids.uid } else { ids.fsuid },
            egid: if real { ids.gid } else { ids.fsgid },
            umask,
            space: process.namespaces.space(),
            user_ns: ids.user_ns.clone(),
            chrooted,
            resolve: 0,
            groups: ids.groups.clone(),
            user: if real { ids.uid } else { ids.euid },
            group: if real { ids.gid } else { ids.egid },
            capabilities: match real {
                false => ids.capabilities.effective(),
                true if ids.user_ns.is_root(ids.uid) => ids.capabilities.permitted(),
                true => 0,
            },
        }
    }

    /// These as those of a process that writes a map (`UserNs::write_map`).
    pub fn writer(&self) -> Writer<'_> {
        Writer { who: Holder { ns: &self.user_ns, euid: self.user, effective: self.capabilities }, egid: self.group }
    }

    /// Whether these credentials hold `capability` over `object`: the rule of
    /// `process::user_ns`.
    pub fn has(&self, capability: u32, object: Over<'_>) -> bool {
        holds_over(Holder { ns: &self.user_ns, euid: self.user, effective: self.capabilities }, capability, object)
    }

    /// `has`, over a file or an object of `attrs`' user and group.
    pub fn has_over(&self, capability: u32, attrs: InodeAttrs) -> bool {
        self.has(capability, Over::File(attrs.uid, attrs.gid))
    }

    /// Whether they may act as the owner of a file or an object with `attrs`: its
    /// owner, or CAP_FOWNER.
    pub fn owns(&self, attrs: InodeAttrs) -> bool {
        self.euid == attrs.uid || self.has(cap::FOWNER, Over::FileOwner(attrs.uid))
    }

    /// Whether a file with `attrs` stays set-group-ID when they change its mode: a
    /// member of its group, or CAP_FSETID (chmod(2)).
    pub fn keeps_set_group(&self, attrs: InodeAttrs) -> bool {
        self.in_group(attrs.gid) || self.has_over(cap::FSETID, attrs)
    }

    /// Whether what they write to loses its set-ID bits, for want of CAP_FSETID.
    pub fn clears_set_id(&self) -> bool {
        !self.has(cap::FSETID, Over::First)
    }

    /// Whether a check of a file with `attrs` needs its access ACL, when it has one:
    /// for neither its owner nor a holder of CAP_DAC_OVERRIDE.
    pub fn needs_acl(&self, attrs: InodeAttrs) -> bool {
        self.euid != attrs.uid && !self.has_over(cap::DAC_OVERRIDE, attrs)
    }

    /// Whether they may search each directory, whoever owns it.
    pub fn searches_all(&self) -> bool {
        self.has(cap::DAC_OVERRIDE, Over::First) || self.has(cap::DAC_READ_SEARCH, Over::First)
    }

    /// Whether capabilities alone grant `wanted` on a file with `attrs`
    /// (capabilities(7)): CAP_DAC_OVERRIDE gives read and write, and execute when the
    /// file is a directory or has an execute bit in one of the three classes.
    /// CAP_DAC_READ_SEARCH gives the read of a file, and the read and search of a
    /// directory. Neither counts over a file whose user or group the caller's user
    /// namespace has no ID for.
    fn overrides(&self, attrs: InodeAttrs, wanted: u32) -> bool {
        if self.has_over(cap::DAC_OVERRIDE, attrs) && (wanted & 1 == 0 || attrs.is_dir() || attrs.mode & 0o111 != 0) {
            return true;
        }
        self.has_over(cap::DAC_READ_SEARCH, attrs) && wanted & !(if attrs.is_dir() { 5 } else { 4 }) == 0
    }

    /// Whether both see the same in a file that is generated for its reader.
    pub fn same_view(&self, other: &Self) -> bool {
        (self.euid, self.egid, self.space, self.capabilities) == (other.euid, other.egid, other.space, other.capabilities)
            && self.user_ns == other.user_ns
            && self.groups == other.groups
    }

    pub fn in_group(&self, gid: Kgid) -> bool {
        self.egid == gid || self.groups.contains(&gid)
    }

    /// Whether the effective or a supplementary group is in `low..=high`.
    pub fn in_group_between(&self, low: u32, high: u32) -> bool {
        let mut own = core::iter::once(&self.egid).chain(self.groups.iter());
        own.any(|gid| self.user_ns.has_group(*gid) && (low..=high).contains(&self.user_ns.gid(*gid)))
    }

    /// Whether these credentials grant `wanted` (read 4, write 2, execute or
    /// search 1, or a sum) on a file with `attrs`. Exactly one class applies:
    /// the owner's bits for the owner, else the group's for a member of the
    /// file's group, else the others'; a class does not fall through to the
    /// next. A capability can grant what the class does not (`overrides`).
    ///
    /// A file marked as having an access ACL is checked fail-closed here:
    /// only the owner and a caller with the capability, whose answers need no ACL entry,
    /// can be granted. The VFS checks on filesystem inodes (`vfs::acl`) pass its
    /// entries to `may_acl` instead; a check without them refuses the caller
    /// rather than grant from the mode.
    pub fn may(&self, attrs: InodeAttrs, wanted: u32) -> bool {
        self.may_acl(attrs, None, wanted)
    }

    /// `may` with the file's access ACL, `acl`, read when `attrs` marks one:
    /// acl(5)'s access check algorithm for a caller who is not the owner and lacks
    /// the capability. With no entries given for a marked file the answer is no.
    pub fn may_acl(&self, attrs: InodeAttrs, acl: Option<&super::attrs::posix_acl::Acl>, wanted: u32) -> bool {
        let mode = attrs.mode;
        if attrs.has_access_acl() && self.euid != attrs.uid {
            return self.overrides(attrs, wanted) || acl.is_some_and(|acl| {
                acl.grants(mode, attrs.uid, attrs.gid, self.euid, |gid| self.in_group(gid), wanted)
            });
        }
        let granted = if self.euid == attrs.uid {
            (mode >> 6) & 7
        } else if self.in_group(attrs.gid) {
            (mode >> 3) & 7
        } else {
            mode & 7
        };
        granted & wanted == wanted || self.overrides(attrs, wanted)
    }

    /// The exec check on a program file with `attrs` on a mount with `flags`:
    /// EACCES when the mount is `noexec` or execute is not granted, else the
    /// identity its set-ID bits confer, which a `nosuid` mount withholds.
    /// The caller has already refused a directory with its own errno.
    pub fn may_exec(
        &self,
        attrs: InodeAttrs,
        flags: MountFlags,
    ) -> Result<crate::process::credentials::ExecIdentity, i32> {
        self.may_exec_acl(attrs, None, flags)
    }

    /// `may_exec` with the program's access ACL (`may_acl`).
    pub fn may_exec_acl(
        &self,
        attrs: InodeAttrs,
        acl: Option<&super::attrs::posix_acl::Acl>,
        flags: MountFlags,
    ) -> Result<crate::process::credentials::ExecIdentity, i32> {
        const EACCES: i32 = 13;
        if flags.noexec || !self.may_acl(attrs, acl, 1) {
            return Err(EACCES);
        }
        Ok(crate::process::credentials::ExecIdentity {
            unreadable: (!self.may_acl(attrs, acl, 4)).then_some((attrs.uid, attrs.gid)),
            ..crate::process::credentials::ExecIdentity::of(attrs, flags.nosuid, &self.user_ns)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials(uid: u32, gid: u32, groups: &[u32]) -> Credentials {
        Credentials { groups: Arc::new(groups.iter().map(|&id| Kgid::stored(id)).collect()), ..Credentials::user(uid, gid) }
    }

    fn attrs(uid: u32, gid: u32, mode: u32) -> InodeAttrs {
        InodeAttrs::new(mode, uid, gid)
    }

    #[test]
    fn permission_classes_do_not_fall_through() {
        let owner = credentials(10, 20, &[30]);
        assert!(!owner.may(attrs(10, 30, 0o004), 4));
        assert!(owner.may(attrs(10, 30, 0o400), 4));
        let member = credentials(11, 20, &[30]);
        assert!(!member.may(attrs(10, 30, 0o004), 4));
        assert!(member.may(attrs(10, 30, 0o040), 4));
        assert!(member.may(attrs(10, 20, 0o020), 2));
        assert!(member.may(attrs(10, 40, 0o006), 6));
        assert!(!member.may(attrs(10, 40, 0o004), 6));
    }

    #[test]
    fn root_execute_policy_preserves_directories() {
        let root = Credentials::kernel();
        assert!(root.may(attrs(10, 20, 0o010000), 6));
        assert!(!root.may(attrs(10, 20, 0o100000), 1));
        assert!(root.may(attrs(10, 20, 0o100001), 1));
        assert!(root.may(attrs(10, 20, 0o040000), 1));
    }

    /// capabilities(7): what CAP_DAC_OVERRIDE and CAP_DAC_READ_SEARCH each give, and user
    /// ID 0 without them, which has the owner's class and no more.
    #[test]
    fn each_capability_gives_its_own_access() {
        let with = |uid, set: &[u32]| Credentials {
            capabilities: set.iter().fold(0, |all, one| all | 1 << one),
            ..credentials(uid, uid, &[])
        };
        let (file, program, dir) = (attrs(10, 20, 0o100000), attrs(10, 20, 0o100001), attrs(10, 20, 0o040000));
        let granted = |who: &Credentials| [file, program, dir].map(|what| {
            (1..8).filter(|&wanted| who.may(what, wanted)).fold(0u32, |all, wanted| all | 1 << wanted)
        });
        // Bit N of each answer: `wanted` N is granted.
        let rw = 1 << 2 | 1 << 4 | 1 << 6;
        assert_eq!(granted(&with(5, &[cap::DAC_OVERRIDE])), [rw, 0b1111_1110, 0b1111_1110]);
        assert_eq!(granted(&with(5, &[cap::DAC_READ_SEARCH])), [1 << 4, 1 << 4 | 1 << 1, 1 << 1 | 1 << 4 | 1 << 5]);
        assert_eq!(granted(&with(0, &[])), [0, 1 << 1, 0]);
        assert!(with(0, &[]).may(attrs(0, 0, 0o100600), 6) && !with(0, &[]).may(attrs(0, 0, 0o100400), 2));
        assert!(with(5, &[cap::FOWNER]).owns(file) && with(10, &[]).owns(file) && !with(0, &[]).owns(file));
    }

    #[test]
    fn an_access_acl_decides_for_everyone_but_root_and_the_owner() {
        use crate::fs::attrs::posix_acl::{self, Acl};
        // owner 10 rw-, user 11 ---, group 20 r--, mask rw-, other rw-.
        let mut value = posix_acl::VERSION.to_le_bytes().to_vec();
        for (tag, perm, id) in [(posix_acl::USER_OBJ, 6u16, u32::MAX), (posix_acl::USER, 0, 11),
            (posix_acl::GROUP_OBJ, 4, u32::MAX), (posix_acl::MASK, 6, u32::MAX), (posix_acl::OTHER, 6, u32::MAX)]
        {
            value.extend_from_slice(&tag.to_le_bytes());
            value.extend_from_slice(&perm.to_le_bytes());
            value.extend_from_slice(&id.to_le_bytes());
        }
        let acl = Acl::parse(&value).unwrap().unwrap();
        let file = attrs(10, 20, 0o100666).with_acl(posix_acl::ACCESS);
        let named = credentials(11, 30, &[]);
        // The mode alone would give user 11 the other class's rw-.
        assert!(named.may(attrs(10, 20, 0o100666), 4));
        assert!(!named.may_acl(file, Some(&acl), 4), "the named entry denies");
        assert!(!named.may(file, 4), "no entries given: fail closed");
        let stranger = credentials(12, 30, &[]);
        assert!(stranger.may_acl(file, Some(&acl), 6) && !stranger.may(file, 4));
        assert!(credentials(10, 30, &[]).may(file, 6), "the owner needs no entry");
        assert!(Credentials::kernel().may(file, 6), "CAP_DAC_OVERRIDE needs no entry");
        assert!(!credentials(13, 20, &[]).may_acl(file, Some(&acl), 2), "the owning group's entry decides");
    }

    #[test]
    fn exec_honours_noexec_and_nosuid() {
        let user = credentials(10, 20, &[]);
        let program = attrs(30, 40, 0o106755);
        let found = user.may_exec(program, MountFlags::default()).unwrap();
        assert_eq!((found.uid, found.gid), (Some(Kuid::stored(30)), Some(Kgid::stored(40))));
        let nosuid = MountFlags { nosuid: true, ..MountFlags::default() };
        assert!(!user.may_exec(program, nosuid).unwrap().any());
        for (mode, unreadable) in [(0o100755, None), (0o100711, Some((Kuid::stored(30), Kgid::stored(40))))] {
            assert_eq!(user.may_exec(attrs(30, 40, mode), nosuid).unwrap().unreadable, unreadable);
        }
        let noexec = MountFlags { noexec: true, ..MountFlags::default() };
        assert_eq!(user.may_exec(program, noexec).err(), Some(13));
        assert_eq!(Credentials::kernel().may_exec(program, noexec).err(), Some(13));
        let no_group_execute = attrs(30, 40, 0o102745);
        assert_eq!(user.may_exec(no_group_execute, MountFlags::default()).unwrap().gid, None);
    }
}
