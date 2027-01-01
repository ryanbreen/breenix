//! A process's user and group identity, and the POSIX rules that change it.
//!
//! One `ProcessCredentials` per process row holds the real, effective and
//! saved set-user-ID and set-group-ID and the supplementary group list. Fork
//! copies it, exec transforms it (`after_exec`), and the set-ID calls change it
//! only through the methods below; the system calls commit each change to the
//! process's threads at once. The capabilities beside the IDs are the thread's own
//! (`process::capability`): privilege is a capability in the effective set, and
//! not a user ID. The file-system IDs are what file permission checks go by. They
//! follow the effective IDs, and only `setfsuid` and `setfsgid` set them apart, in
//! the calling thread alone (setfsuid(2), setfsgid(2)).
//!
//! The IDs are the kernel's (`fs::ids`), and `user_ns` is the user namespace that
//! the process is in: a system call's own numbers become these, or are refused, before
//! they get here (`process::user_ns`).

use crate::fs::attrs::{Kgid, Kuid};
use crate::process::capability::{self as cap, Capabilities, Exec, FileCapabilities};
use crate::process::user_ns::{holds_over, Holder, Over, UserNs};
use crate::syscall::errno::{EINVAL, EPERM};
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The most supplementary groups a process may hold.
pub const NGROUPS_MAX: usize = 65536;

#[derive(Clone, PartialEq, Eq)]
pub struct ProcessCredentials {
    /// Real user ID.
    pub uid: Kuid,
    /// Effective user ID.
    pub euid: Kuid,
    /// Saved set-user-ID.
    pub suid: Kuid,
    /// Real group ID.
    pub gid: Kgid,
    /// Effective group ID.
    pub egid: Kgid,
    /// Saved set-group-ID.
    pub sgid: Kgid,
    /// File-system user ID, the thread's own.
    pub fsuid: Kuid,
    /// File-system group ID, the thread's own.
    pub fsgid: Kgid,
    /// Supplementary group membership, shared until setgroups replaces it.
    pub groups: Arc<Vec<Kgid>>,
    /// The user namespace the IDs and the capabilities belong to.
    pub user_ns: UserNs,
    /// The user namespace whose CAP_SYS_PTRACE the process's memory asks for
    /// while inspection is blocked: the one it was in when its program began, or,
    /// for a program that its caller may not read, one above where that caller
    /// has nothing of its own (`after_exec`).
    pub image_ns: UserNs,
    /// Effective IDs changed at or since exec. Only a plain exec resets
    /// this protection (PR_SET_DUMPABLE(2const), ptrace(2)).
    pub inspection_blocked: bool,
    /// The program's file gave its user capabilities (`secure`).
    pub gained: bool,
    /// PR_SET_NO_NEW_PRIVS(2const): an exec confers no identity. It is the
    /// thread's own, and no call clears it: fork, clone, spawn, and exec
    /// carry it with these credentials, and a sibling's change of IDs
    /// leaves it (`adopt`).
    pub no_new_privs: bool,
    /// The thread's capability sets and securebits. Fork, clone, and spawn
    /// carry them; a change of user IDs and an exec change them by the rules of
    /// capabilities(7).
    pub capabilities: Capabilities,
}

/// What an executable file confers at exec: its owner when its set-user-ID
/// bit is set, and its group when its set-group-ID bit and its group execute
/// bit are both set. A set-group-ID bit without group execute confers no group:
/// System V used that combination to mark a file for mandatory locking, and
/// a program no group member may execute has no group identity to run with.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ExecIdentity {
    pub uid: Option<Kuid>,
    pub gid: Option<Kgid>,
    /// Who executes it may not read it, so its process is not dumpable: its
    /// memory would show the file. The file's owner says whose secret that is.
    pub unreadable: Option<(Kuid, Kgid)>,
    /// Its own capabilities, which are not withheld with the IDs: then they give nothing
    /// that the caller lacks.
    pub capabilities: Option<FileCapabilities>,
}

impl ExecIdentity {
    /// The identity a file with these attributes confers in the user namespace
    /// `ns`; an empty one when it is on a filesystem mounted `nosuid`, or when its
    /// user or its group has no ID there (user_namespaces(7), "Set-user-ID and
    /// set-group-ID programs").
    pub fn of(attrs: crate::fs::attrs::InodeAttrs, nosuid: bool, ns: &UserNs) -> Self {
        if nosuid || !ns.has_user(attrs.uid) || !ns.has_group(attrs.gid) {
            return Self::default();
        }
        let mode = attrs.mode;
        Self {
            uid: (mode & 0o4000 != 0).then_some(attrs.uid),
            gid: (mode & 0o2010 == 0o2010).then_some(attrs.gid),
            ..Self::default()
        }
    }

    /// Whether the file confers any identity, or has capabilities.
    pub fn any(&self) -> bool {
        self.uid.is_some() || self.gid.is_some() || self.capabilities.is_some()
    }
}

impl ProcessCredentials {
    /// IDs of 0 and no supplementary groups: the first process's identity.
    /// The boot and test form of `try_root`: a refusal stops the kernel.
    pub fn root() -> Self {
        Self::try_root().expect("boot: root credentials")
    }

    /// `root`, refused before anything holding it is published when its
    /// group list cannot be allocated (E1-13).
    pub fn try_root() -> Result<Self, alloc::alloc::AllocError> {
        Ok(Self {
            uid: Kuid::ROOT,
            euid: Kuid::ROOT,
            suid: Kuid::ROOT,
            gid: Kgid::ROOT,
            egid: Kgid::ROOT,
            sgid: Kgid::ROOT,
            fsuid: Kuid::ROOT,
            fsgid: Kgid::ROOT,
            groups: Arc::try_new(Vec::new())?,
            user_ns: UserNs::FIRST,
            image_ns: UserNs::FIRST,
            inspection_blocked: false,
            gained: false,
            no_new_privs: false,
            capabilities: Capabilities::ROOT,
        })
    }

    /// Take the identity another thread of this process has changed to. The IDs
    /// and groups are the process's; no_new_privs and the capabilities stay this
    /// thread's, and the change of user IDs acts on them as on the caller's. The
    /// file-system IDs follow only the IDs that changed.
    pub fn adopt(&mut self, changed: &Self) {
        let capabilities = self.capabilities.after_ids(self.roots(self.user_ids()), self.roots(changed.user_ids()));
        let same_user = self.user_ids() == changed.user_ids();
        let same_group = [self.gid, self.egid, self.sgid] == [changed.gid, changed.egid, changed.sgid];
        *self = Self {
            no_new_privs: self.no_new_privs,
            capabilities,
            fsuid: if same_user { self.fsuid } else { changed.fsuid },
            fsgid: if same_group { self.fsgid } else { changed.fsgid },
            ..changed.clone()
        };
    }

    /// Whether these credentials hold `capability` over `object`: the rule of
    /// `process::user_ns`.
    pub fn has(&self, capability: u32, object: Over<'_>) -> bool {
        holds_over(self.holder(), capability, object)
    }

    fn holder(&self) -> Holder<'_> {
        Holder { ns: &self.user_ns, euid: self.euid, effective: self.capabilities.effective() }
    }

    /// Whether the limits on what one user may hold of what all share do not
    /// hold for it (pipe(7), unix(7)).
    pub fn past_user_limits(&self) -> bool {
        self.has(cap::SYS_RESOURCE, Over::First) || self.has(cap::SYS_ADMIN, Over::First)
    }

    /// The real, effective, and saved user IDs.
    fn user_ids(&self) -> [Kuid; 3] {
        [self.uid, self.euid, self.suid]
    }

    /// Which of `ids` are user 0 in this user namespace.
    fn roots(&self, ids: [Kuid; 3]) -> [bool; 3] {
        ids.map(|id| self.user_ns.is_root(id))
    }

    /// Move to the user namespace `ns`, with every capability in it and none in
    /// another (user_namespaces(7), "Capabilities"). The IDs stay the kernel's.
    pub fn enter(&mut self, ns: UserNs) {
        self.user_ns = ns;
        self.capabilities = Capabilities::ROOT;
    }

    /// Let go of the user namespace, for a process that was reaped, so that a namespace ends with the
    /// last process in it and not when that one's memory is gone. No right is left.
    pub fn leave(&mut self) {
        (self.user_ns, self.image_ns) = (UserNs::FIRST, UserNs::FIRST);
        self.capabilities = Capabilities::NONE;
    }

    /// Set the three user IDs, with what that does to inspection and to the
    /// capabilities.
    fn set_user_ids(&mut self, ids: [Kuid; 3]) {
        self.inspection_blocked |= self.euid != ids[1];
        self.capabilities = self.capabilities.after_ids(self.roots(self.user_ids()), self.roots(ids));
        [self.uid, self.euid, self.suid] = ids;
        self.fsuid = self.euid;
    }

    /// Set the three group IDs.
    fn set_group_ids(&mut self, ids: [Kgid; 3]) {
        self.inspection_blocked |= self.egid != ids[1];
        [self.gid, self.egid, self.sgid] = ids;
        self.fsgid = self.egid;
    }

    /// setfsuid: the file-system user ID becomes `id`, if that is a user, when it
    /// is the real, effective, saved, or file-system user ID, or with CAP_SETUID.
    /// The answer is the ID it had, whether it changed or not.
    pub fn setfsuid(&mut self, id: Option<Kuid>) -> Kuid {
        let old = self.fsuid;
        let may = |id: &Kuid| self.has(cap::SETUID, Over::Own) || *id == old || self.user_ids().contains(id);
        if let Some(id) = id.filter(may) {
            let root = |id| self.user_ns.is_root(id);
            self.capabilities = self.capabilities.after_file_id(root(old), root(id));
            self.inspection_blocked |= old != id;
            self.fsuid = id;
        }
        old
    }

    /// setfsgid: the same rule for the group ID, with CAP_SETGID.
    pub fn setfsgid(&mut self, id: Option<Kgid>) -> Kgid {
        let old = self.fsgid;
        let may = |id: &Kgid| self.has(cap::SETGID, Over::Own) || *id == old || [self.gid, self.egid, self.sgid].contains(id);
        if let Some(id) = id.filter(may) {
            self.inspection_blocked |= old != id;
            self.fsgid = id;
        }
        old
    }

    /// setuid: with CAP_SETUID, set all three user IDs; otherwise only the
    /// effective one, and only to the real or saved user ID.
    pub fn setuid(&mut self, uid: Kuid) -> Result<(), u64> {
        if self.has(cap::SETUID, Over::Own) {
            self.set_user_ids([uid; 3]);
        } else if uid == self.uid || uid == self.suid {
            self.set_user_ids([self.uid, uid, self.suid]);
        } else {
            return Err(EPERM as u64);
        }
        Ok(())
    }

    /// setgid: the same rule for the group IDs, with CAP_SETGID.
    pub fn setgid(&mut self, gid: Kgid) -> Result<(), u64> {
        if self.has(cap::SETGID, Over::Own) {
            self.set_group_ids([gid; 3]);
        } else if gid == self.gid || gid == self.sgid {
            self.set_group_ids([self.gid, gid, self.sgid]);
        } else {
            return Err(EPERM as u64);
        }
        Ok(())
    }

    /// setresuid: see `set_real_effective_saved`.
    /// A call that leaves all three leaves the file-system ID too.
    pub fn setresuid(&mut self, new: [Option<Kuid>; 3]) -> Result<(), u64> {
        if new == [None; 3] {
            return Ok(());
        }
        let old = [self.uid, self.euid, self.suid];
        let ids = set_real_effective_saved(old, new, self.has(cap::SETUID, Over::Own))?;
        self.set_user_ids(ids);
        Ok(())
    }

    /// setresgid: see `set_real_effective_saved`.
    pub fn setresgid(&mut self, new: [Option<Kgid>; 3]) -> Result<(), u64> {
        if new == [None; 3] {
            return Ok(());
        }
        let old = [self.gid, self.egid, self.sgid];
        let ids = set_real_effective_saved(old, new, self.has(cap::SETGID, Over::Own))?;
        self.set_group_ids(ids);
        Ok(())
    }

    /// setgroups: only a process with CAP_SETGID may replace its supplementary groups,
    /// and only where its user namespace has not given that up.
    pub fn setgroups(&mut self, groups: Arc<Vec<Kgid>>) -> Result<(), u64> {
        if !self.has(cap::SETGID, Over::Own) || !self.user_ns.may_setgroups() {
            return Err(EPERM as u64);
        }
        if groups.len() > NGROUPS_MAX {
            return Err(EINVAL as u64);
        }
        self.groups = groups;
        Ok(())
    }

    /// setreuid: see `set_real_effective`.
    pub fn setreuid(&mut self, real: Option<Kuid>, effective: Option<Kuid>) -> Result<(), u64> {
        let ids = set_real_effective([self.uid, self.euid, self.suid], real, effective, self.has(cap::SETUID, Over::Own))?;
        self.set_user_ids(ids);
        Ok(())
    }

    /// setregid: see `set_real_effective`.
    pub fn setregid(&mut self, real: Option<Kgid>, effective: Option<Kgid>) -> Result<(), u64> {
        let ids = set_real_effective([self.gid, self.egid, self.sgid], real, effective, self.has(cap::SETGID, Over::Own))?;
        self.set_group_ids(ids);
        Ok(())
    }

    /// The credentials these become when their process executes an image that
    /// confers `image`. `shared_fs` says that a process outside the caller's
    /// shares its working directory, root, and umask (CLONE_FS) and outlives
    /// the exec: it could move them under a program that trusts them.
    ///
    /// - An ID the image confers becomes the effective one, unless
    ///   no_new_privs is set or the file-system context is shared
    ///   (PR_SET_NO_NEW_PRIVS(2const); `docs/users/design.md`, "Set-ID exec").
    /// - The saved IDs are then copied from the effective ones, set-ID or not.
    ///   The real IDs and the supplementary groups stay (POSIX.1-2024 exec,
    ///   execve(2)).
    /// - Inspection is blocked when an effective ID changed, when the caller
    ///   may not read the file, or when the file gave capabilities that the caller
    ///   lacked, and open again after any other exec (PR_SET_DUMPABLE(2const)).
    /// - The user namespace stays. A program that the caller may not read is the
    ///   secret of the nearest one above that has its file's owner, whose
    ///   CAP_SYS_PTRACE then opens it.
    /// - The capabilities follow the IDs that the program starts with
    ///   (`Capabilities::after_exec`). What withholds an identity also keeps the
    ///   exec from adding a capability.
    pub fn after_exec(&self, image: ExecIdentity, shared_fs: bool) -> Self {
        let confined = self.no_new_privs || shared_fs;
        let unreadable = image.unreadable;
        let file = image.capabilities;
        let image = if confined { ExecIdentity { capabilities: file, ..ExecIdentity::default() } } else { image };
        let mut image_ns = &self.user_ns;
        if let Some((user, group)) = unreadable {
            while !image_ns.has_user(user) || !image_ns.has_group(group) {
                image_ns = image_ns.parent().unwrap_or(&UserNs::FIRST);
            }
        }
        let euid = image.uid.unwrap_or(self.euid);
        let egid = image.gid.unwrap_or(self.egid);
        let real_root = self.user_ns.is_root(self.uid);
        let capabilities = self.capabilities.after_exec(Exec {
            real_root,
            effective_root: self.user_ns.is_root(euid),
            set_id: image.any(),
            confined,
            file,
        });
        let more = file.is_some() && capabilities.permitted() & !self.capabilities.permitted() != 0;
        Self {
            euid,
            suid: euid,
            egid,
            sgid: egid,
            fsuid: euid,
            fsgid: egid,
            inspection_blocked: unreadable.is_some() || (euid, egid) != (self.euid, self.egid) || more,
            gained: !real_root && file.is_some_and(|own| own.effective || capabilities.permitted() != 0),
            capabilities,
            image_ns: image_ns.clone(),
            ..self.clone()
        }
    }

    /// Whether a program running with these credentials must start in secure
    /// mode (AT_SECURE): its effective identity is not its real one, or its file gave it
    /// capabilities and its user is not user 0.
    pub fn secure(&self) -> bool {
        self.euid != self.uid || self.egid != self.gid || self.gained
    }

    /// prctl(2)'s "dumpable": false once the effective IDs changed, or the
    /// program asked for it, and true again after an ordinary exec.
    pub fn dumpable(&self) -> bool {
        !self.inspection_blocked
    }

    pub fn set_dumpable(&mut self, dumpable: bool) {
        self.inspection_blocked = !dumpable;
    }

    /// Whether this process may read `target`'s private state
    /// (`ProcessManager::may_access`): with CAP_SYS_PTRACE over the target's user
    /// namespace it may, though the one that its program began in decides while it is not
    /// dumpable; otherwise this process's real user and group must equal each of the
    /// target's three, the target must have kept its effective IDs at and since exec, be
    /// in the same user namespace, and hold no capability that this process lacks
    /// (ptrace(2), "Ptrace access mode checking").
    pub fn may_inspect(&self, target: &ProcessCredentials) -> bool {
        if self.may_trace(target) {
            return true;
        }
        !target.inspection_blocked
            && target.user_ns == self.user_ns
            && target.capabilities.permitted() & !self.capabilities.permitted() == 0
            && [target.uid, target.euid, target.suid].iter().all(|&id| id == self.uid)
            && [target.gid, target.egid, target.sgid].iter().all(|&id| id == self.gid)
    }

    /// Whether CAP_SYS_PTRACE opens `target` to this process.
    pub fn may_trace(&self, target: &ProcessCredentials) -> bool {
        self.has(cap::SYS_PTRACE, Over::Owner(&target.user_ns))
            && (!target.inspection_blocked || self.has(cap::SYS_PTRACE, Over::Owner(&target.image_ns)))
    }

    /// Whether this process may change `target`'s scheduling priority:
    /// with CAP_SYS_NICE over the target's user namespace, or its effective user ID is the target's real or effective one.
    pub fn may_renice(&self, target: &ProcessCredentials) -> bool {
        self.has(cap::SYS_NICE, Over::Owner(&target.user_ns)) || self.euid == target.uid || self.euid == target.euid
    }
}

/// The setresuid/setresgid rule on `[real, effective, saved]`. A privileged
/// caller may set each to any value. Unprivileged, each new ID must be one of
/// the three current ones, so a program can drop or swap its identities in one
/// call and cannot gain one it does not hold. None leaves an ID unchanged.
/// When one ID is refused, the call changes no ID.
fn set_real_effective_saved<Id: Copy + PartialEq>(old: [Id; 3], new: [Option<Id>; 3], privileged: bool) -> Result<[Id; 3], u64> {
    let mut ids = old;
    for (slot, id) in ids.iter_mut().zip(new) {
        let Some(id) = id else { continue };
        if !privileged && !old.contains(&id) {
            return Err(EPERM as u64);
        }
        *slot = id;
    }
    Ok(ids)
}

/// The setreuid/setregid rule on `[real, effective, saved]`, within what
/// POSIX allows. Unprivileged, the real ID may become the real or effective
/// one, and the effective ID the real, effective or saved one. The saved ID
/// takes the new effective ID whenever the real ID is set, or the effective
/// ID is set to something other than the old real ID, so a program that
/// swaps its real and effective IDs cannot later regain the old effective one
/// through the saved ID unless it kept it deliberately.
fn set_real_effective<Id: Copy + PartialEq>(
    old: [Id; 3], real: Option<Id>, effective: Option<Id>, privileged: bool,
) -> Result<[Id; 3], u64> {
    let [old_real, old_effective, old_saved] = old;
    let mut new = old;
    if let Some(real) = real {
        if !privileged && real != old_real && real != old_effective {
            return Err(EPERM as u64);
        }
        new[0] = real;
    }
    if let Some(effective) = effective {
        if !privileged && effective != old_real && effective != old_effective && effective != old_saved {
            return Err(EPERM as u64);
        }
        new[1] = effective;
    }
    if real.is_some() || effective.is_some_and(|effective| effective != old_real) {
        new[2] = new[1];
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(id: u32) -> Kuid {
        Kuid::stored(id)
    }

    fn g(id: u32) -> Kgid {
        Kgid::stored(id)
    }

    fn user(uid: u32, gid: u32) -> ProcessCredentials {
        let mut cred = ProcessCredentials::root();
        cred.setresgid([Some(g(gid)); 3]).unwrap();
        cred.setresuid([Some(u(uid)); 3]).unwrap();
        cred.inspection_blocked = false;
        cred
    }

    #[test]
    fn a_file_system_id_stands_apart_until_an_id_changes() {
        let mut root = ProcessCredentials::root();
        assert_eq!(root.setfsuid(Some(u(1000))), 0);
        assert_eq!([root.fsuid.number(), root.euid.number()], [1000, 0]);
        assert!(!root.has(cap::DAC_OVERRIDE, Over::First) && !root.has(cap::CHOWN, Over::First) && root.has(cap::SETUID, Over::First));
        assert_eq!(root.setfsuid(None), 1000);
        assert_eq!(root.setfsuid(Some(u(0))), 1000);
        assert!(root.has(cap::DAC_OVERRIDE, Over::First) && root.has(cap::CHOWN, Over::First));
        assert_eq!(root.setfsgid(Some(g(5))), 0);
        let mut sibling = ProcessCredentials::root();
        sibling.adopt(&root);
        assert_eq!(sibling.fsgid, 0);

        let mut user = user(10, 20);
        user.suid = u(12);
        assert_eq!(user.setfsuid(Some(u(11))), 10);
        assert_eq!(user.setfsuid(Some(u(12))), 10);
        assert_eq!(user.setfsgid(Some(g(21))), 20);
        assert_eq!([user.fsuid.number(), user.fsgid.number()], [12, 20]);
        user.setresuid([None, None, None]).unwrap();
        assert_eq!(user.fsuid, 12);
        user.setresuid([None, Some(u(10)), None]).unwrap();
        assert_eq!(user.fsuid, 10);
        assert_eq!(user.after_exec(ExecIdentity { uid: Some(u(3)), ..Default::default() }, false).fsuid, 3);
    }

    #[test]
    fn setres_takes_only_current_ids_unprivileged() {
        let mut cred = user(10, 20);
        cred.euid = u(11);
        cred.suid = u(12);
        assert_eq!(cred.setresuid([Some(u(12)), Some(u(10)), Some(u(11))]), Ok(()));
        assert_eq!([cred.uid.number(), cred.euid.number(), cred.suid.number()], [12, 10, 11]);
        assert_eq!(cred.setresuid([Some(u(13)), None, None]), Err(EPERM as u64));
        assert_eq!(cred.setresuid([None, Some(u(0)), None]), Err(EPERM as u64));
        assert_eq!([cred.uid.number(), cred.euid.number(), cred.suid.number()], [12, 10, 11]);
        assert_eq!(cred.setresgid([Some(g(20)), Some(g(20)), Some(g(21))]), Err(EPERM as u64));
        let mut root = ProcessCredentials::root();
        assert_eq!(root.setresgid([Some(g(30)), Some(g(31)), Some(g(32))]), Ok(()));
        assert_eq!(root.setresuid([Some(u(40)), Some(u(41)), Some(u(42))]), Ok(()));
        assert_eq!([root.uid.number(), root.euid.number(), root.suid.number(), root.gid.number(), root.egid.number(), root.sgid.number()], [40, 41, 42, 30, 31, 32]);
    }

    #[test]
    fn setgroups_needs_privilege() {
        let mut cred = user(10, 20);
        assert_eq!(cred.setgroups(Arc::new(alloc::vec![g(1)])), Err(EPERM as u64));
        let mut root = ProcessCredentials::root();
        assert_eq!(root.setgroups(Arc::new(alloc::vec![g(1), g(2)])), Ok(()));
        assert_eq!(*root.groups, [1, 2]);
    }

    #[test]
    fn inspection_after_drop_requires_plain_exec() {
        let mut daemon = ProcessCredentials::root();
        daemon.setresgid([Some(g(6)), Some(g(6)), Some(g(6))]).unwrap();
        daemon.setresuid([Some(u(5)), Some(u(5)), Some(u(5))]).unwrap();
        let peer = user(5, 6);
        assert!(!peer.may_inspect(&daemon));
        let mut clean = daemon.after_exec(ExecIdentity::default(), false);
        clean.setuid(u(5)).unwrap();
        assert!(peer.may_inspect(&clean));
        // Nor may anyone look into a program that its caller could not read.
        for confined in [false, true] {
            let closed = clean.after_exec(ExecIdentity { unreadable: Some((u(5), g(6))), ..Default::default() }, confined);
            assert!(!closed.dumpable() && !peer.may_inspect(&closed));
        }
        let mut group = ProcessCredentials::root();
        group.setuid(u(5)).unwrap();
        group = group.after_exec(ExecIdentity::default(), false);
        group.gid = g(6);
        group.setregid(Some(g(6)), Some(g(6))).unwrap();
        assert!(!peer.may_inspect(&group));
    }

    #[test]
    fn exec_under_no_new_privs_gains_nothing() {
        let set_id = ExecIdentity { uid: Some(u(0)), gid: Some(g(0)), ..Default::default() };
        let mut me = user(5, 6);
        assert_eq!((me.after_exec(set_id, false).euid, me.no_new_privs), (u(0), false));
        me.no_new_privs = true;
        let ran = me.after_exec(set_id, false);
        assert_eq!([ran.uid.number(), ran.euid.number(), ran.suid.number(), ran.gid.number(), ran.egid.number(), ran.sgid.number()], [5, 5, 5, 6, 6, 6]);
        assert!(ran.no_new_privs && !ran.secure() && !ran.inspection_blocked);
        // The same exec from root keeps what root already holds.
        let mut root = ProcessCredentials::root();
        root.no_new_privs = true;
        let ran = root.after_exec(ExecIdentity { uid: Some(u(5)), gid: Some(g(6)), ..Default::default() }, false);
        assert_eq!((ran.euid, ran.egid, ran.no_new_privs), (u(0), g(0), true));
        // An effective ID the caller already had stays, and becomes the saved one.
        let mut toggled = user(5, 6);
        (toggled.euid, toggled.no_new_privs) = (u(7), true);
        let ran = toggled.after_exec(set_id, false);
        assert_eq!([ran.uid.number(), ran.euid.number(), ran.suid.number()], [5, 7, 7]);
    }

    /// POSIX.1-2024 exec, "set-user-ID", for each caller (its three user and
    /// three group IDs, equal or not, root's among them), each identity
    /// a file can confer, and each reason to withhold it. The expected value
    /// is worked out one field at a time from the rule for that field.
    #[test]
    fn exec_identity_in_every_combination() {
        const IDS: [u32; 3] = [0, 5, 7];
        let triples = || IDS.iter().flat_map(|&real| IDS.iter().flat_map(move |&effective| {
            IDS.iter().map(move |&saved| [real, effective, saved])
        }));
        let conferred = [None, Some(0), Some(5), Some(7)];
        let one_kind = |[real, effective, _]: [u32; 3], file: Option<u32>, withheld: bool| match file {
            Some(id) if !withheld => [real, id, id],
            _ => [real, effective, effective],
        };
        let mut checked = 0;
        for users in triples() {
            for groups in triples() {
                for (uid, gid) in conferred.iter().flat_map(|&uid| conferred.iter().map(move |&gid| (uid, gid))) {
                    for flags in 0..8 {
                        let [no_new_privs, shared_fs, blocked] = [1, 2, 4].map(|bit| flags & bit != 0);
                        let mut old = ProcessCredentials::root();
                        [old.uid, old.euid, old.suid] = users.map(u);
                        [old.gid, old.egid, old.sgid] = groups.map(g);
                        old.groups = Arc::new(alloc::vec![g(8), g(9)]);
                        (old.no_new_privs, old.inspection_blocked) = (no_new_privs, blocked);
                        let new = old.after_exec(ExecIdentity { uid: uid.map(u), gid: gid.map(g), ..Default::default() }, shared_fs);

                        let withheld = no_new_privs || shared_fs;
                        let [new_users, new_groups] =
                            [one_kind(users, uid, withheld), one_kind(groups, gid, withheld)];
                        assert_eq!([new.uid.number(), new.euid.number(), new.suid.number()], new_users, "{users:?} {uid:?} {flags}");
                        assert_eq!([new.gid.number(), new.egid.number(), new.sgid.number()], new_groups, "{groups:?} {gid:?} {flags}");
                        assert!(Arc::ptr_eq(&new.groups, &old.groups));
                        assert_eq!(new.no_new_privs, no_new_privs);
                        assert_eq!(new.inspection_blocked, new_users[1] != users[1] || new_groups[1] != groups[1]);
                        // getauxval(3), AT_SECURE: an effective ID that is not the real one.
                        assert_eq!(new.secure(), new_users[1] != users[0] || new_groups[1] != groups[0]);
                        // Privilege comes from the file or the old effective ID, never from the real or saved one.
                        let root_file = uid == Some(0) && !withheld;
                        assert_eq!(new.has(cap::SYS_ADMIN, Over::First), root_file || new_users[1] == 0, "{users:?} {uid:?} {flags}");
                        assert!(!new.has(cap::SYS_ADMIN, Over::First) || root_file || old.euid == 0);
                        checked += 1;
                    }
                }
            }
        }
        assert_eq!(checked, 27 * 27 * 16 * 8);
    }

    #[test]
    fn a_file_confers_only_what_its_mode_and_mount_allow() {
        for bits in 0..8u32 {
            let [set_uid, set_gid, group_execute] = [1, 2, 4].map(|bit| bits & bit != 0);
            let mode = 0o705 | u32::from(set_uid) << 11 | u32::from(set_gid) << 10 | u32::from(group_execute) << 3;
            let attrs = crate::fs::attrs::InodeAttrs::new(mode, 7, 8);
            let identity = ExecIdentity::of(attrs, false, &UserNs::FIRST);
            assert_eq!(identity.uid, set_uid.then_some(u(7)), "{mode:o}");
            assert_eq!(identity.gid, (set_gid && group_execute).then_some(g(8)), "{mode:o}");
            assert!(!ExecIdentity::of(attrs, true, &UserNs::FIRST).any(), "{mode:o} on a nosuid mount");
        }
    }

    #[test]
    fn a_sibling_commit_keeps_each_threads_no_new_privs() {
        for (caller, sibling) in [(true, false), (false, true), (true, true)] {
            let mut changed = ProcessCredentials::root();
            changed.no_new_privs = caller;
            changed.setuid(u(5)).unwrap();
            let mut row = ProcessCredentials::root();
            row.no_new_privs = sibling;
            row.adopt(&changed);
            assert_eq!((row.uid, row.euid, row.suid, row.no_new_privs), (u(5), u(5), u(5), sibling));
            assert!(row.inspection_blocked);
        }
    }

    /// capabilities(7): each check has its own capability, and none goes by the user ID.
    #[test]
    fn each_call_asks_for_its_own_capability() {
        let with = |kept: &[u32]| {
            let mut cred = user(5, 6);
            cred.capabilities = ProcessCredentials::root().capabilities;
            let set = kept.iter().fold(0, |all, &one| all | 1 << one);
            cred.capabilities = cred.capabilities.set(cap::Sets { effective: set, permitted: set, inheritable: 0 }).unwrap();
            cred
        };
        let [none, setuid, setgid] = [with(&[]), with(&[cap::SETUID]), with(&[cap::SETGID])];
        let mut root = ProcessCredentials::root();
        root.capabilities = none.capabilities;
        for (who, users, groups) in [(&none, false, false), (&root, false, false), (&setuid, true, false), (&setgid, false, true)] {
            let can = |change: fn(&mut ProcessCredentials) -> Result<(), u64>| change(&mut who.clone()).is_ok();
            assert_eq!([can(|c| c.setuid(u(9))), can(|c| c.setreuid(Some(u(9)), Some(u(9)))), can(|c| c.setresuid([Some(u(9)), Some(u(9)), Some(u(9))]))], [users; 3]);
            assert_eq!([can(|c| c.setgid(g(9))), can(|c| c.setregid(Some(g(9)), Some(g(9)))), can(|c| c.setresgid([Some(g(9)), Some(g(9)), Some(g(9))]))], [groups; 3]);
            assert_eq!(can(|c| c.setgroups(Arc::new(Vec::new()))), groups);
            assert!(!who.may_inspect(&user(7, 8)) && !who.may_renice(&user(7, 8)));
        }
        assert!(with(&[cap::SYS_PTRACE]).may_inspect(&user(7, 8)) && with(&[cap::SYS_NICE]).may_renice(&user(7, 8)));
        // ptrace(2): the same IDs do not do when the target holds more.
        assert!(!none.may_inspect(&setuid) && setuid.may_inspect(&none) && setuid.may_inspect(&setuid));
    }

    #[test]
    fn inspection_needs_matching_ids_and_no_gain() {
        let me = user(5, 6);
        assert!(me.may_inspect(&user(5, 6)));
        assert!(ProcessCredentials::root().may_inspect(&user(7, 8)));
        let mut other = user(5, 6);
        other.suid = u(0);
        assert!(!me.may_inspect(&other));
        let mut group = user(5, 6);
        group.egid = g(9);
        assert!(!me.may_inspect(&group));
        let setuid = me.after_exec(ExecIdentity { uid: Some(u(7)), gid: None, ..Default::default() }, false);
        assert!(setuid.inspection_blocked);
        let mut dropped = setuid.clone();
        dropped.setuid(u(5)).unwrap();
        assert!(!me.may_inspect(&dropped));
        assert!(!me.after_exec(ExecIdentity::default(), false).inspection_blocked);
    }
}
