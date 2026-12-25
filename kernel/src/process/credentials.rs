//! A process's user and group identity, and the POSIX rules that change it.
//!
//! One `ProcessCredentials` per process row holds the real, effective and
//! saved set-user-ID and set-group-ID and the supplementary group list. Fork
//! copies it, exec transforms it (`after_exec`), and the set-ID calls change it
//! only through the methods below; the system calls commit each change to the
//! process's threads at once. A process whose effective user ID is 0 holds
//! the privileges these rules name: there is no finer split of privilege (the
//! POSIX.1e capability draft was withdrawn). There is no separate filesystem
//! user ID: permission checks use the effective IDs.

use crate::syscall::errno::{EINVAL, EPERM};
use alloc::sync::Arc;
use alloc::vec::Vec;

/// The ID argument that leaves an ID unchanged in setreuid, setregid,
/// setresuid and setresgid.
pub const KEEP_ID: u32 = u32::MAX;

/// The most supplementary groups a process may hold.
pub const NGROUPS_MAX: usize = 65536;

#[derive(Clone, PartialEq, Eq)]
pub struct ProcessCredentials {
    /// Real user ID.
    pub uid: u32,
    /// Effective user ID.
    pub euid: u32,
    /// Saved set-user-ID.
    pub suid: u32,
    /// Real group ID.
    pub gid: u32,
    /// Effective group ID.
    pub egid: u32,
    /// Saved set-group-ID.
    pub sgid: u32,
    /// Supplementary group membership, shared until setgroups replaces it.
    pub groups: Arc<Vec<u32>>,
    /// Effective IDs changed at or since exec. Only a plain exec resets
    /// this protection (PR_SET_DUMPABLE(2const), ptrace(2)).
    pub inspection_blocked: bool,
    /// PR_SET_NO_NEW_PRIVS(2const): an exec confers no identity. It is the
    /// thread's own, and no call clears it: fork, clone, spawn, and exec
    /// carry it with these credentials, and a sibling's change of IDs
    /// leaves it (`adopt`).
    pub no_new_privs: bool,
}

/// What an executable file confers at exec: its owner when its set-user-ID
/// bit is set, and its group when its set-group-ID bit and its group execute
/// bit are both set. A set-group-ID bit without group execute confers no group:
/// System V used that combination to mark a file for mandatory locking, and
/// a program no group member may execute has no group identity to run with.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ExecIdentity {
    pub uid: Option<u32>,
    pub gid: Option<u32>,
}

impl ExecIdentity {
    /// The identity a file with these attributes confers; an empty one when
    /// it is on a filesystem mounted `nosuid`.
    pub fn of(attrs: crate::fs::attrs::InodeAttrs, nosuid: bool) -> Self {
        if nosuid {
            return Self::default();
        }
        let mode = attrs.mode;
        Self {
            uid: (mode & 0o4000 != 0).then_some(attrs.uid),
            gid: (mode & 0o2010 == 0o2010).then_some(attrs.gid),
        }
    }

    /// Whether the file confers any identity.
    pub fn any(&self) -> bool {
        self.uid.is_some() || self.gid.is_some()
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
            uid: 0,
            euid: 0,
            suid: 0,
            gid: 0,
            egid: 0,
            sgid: 0,
            groups: Arc::try_new(Vec::new())?,
            inspection_blocked: false,
            no_new_privs: false,
        })
    }

    /// Take the identity another thread of this process has changed to. The IDs
    /// and groups are the process's; no_new_privs stays this thread's.
    pub fn adopt(&mut self, changed: &Self) {
        *self = Self { no_new_privs: self.no_new_privs, ..changed.clone() };
    }

    pub fn privileged(&self) -> bool {
        self.euid == 0
    }

    /// setuid: privileged, set all three user IDs; otherwise only the
    /// effective one, and only to the real or saved user ID.
    pub fn setuid(&mut self, uid: u32) -> Result<(), u64> {
        if uid == KEEP_ID {
            return Err(EINVAL as u64);
        }
        let changed = self.euid != uid;
        if self.privileged() {
            (self.uid, self.euid, self.suid) = (uid, uid, uid);
        } else if uid == self.uid || uid == self.suid {
            self.euid = uid;
        } else {
            return Err(EPERM as u64);
        }
        self.inspection_blocked |= changed;
        Ok(())
    }

    /// setgid: the same rule for the group IDs, with privilege still taken
    /// from the effective user ID.
    pub fn setgid(&mut self, gid: u32) -> Result<(), u64> {
        if gid == KEEP_ID {
            return Err(EINVAL as u64);
        }
        let changed = self.egid != gid;
        if self.privileged() {
            (self.gid, self.egid, self.sgid) = (gid, gid, gid);
        } else if gid == self.gid || gid == self.sgid {
            self.egid = gid;
        } else {
            return Err(EPERM as u64);
        }
        self.inspection_blocked |= changed;
        Ok(())
    }

    /// setresuid: see `set_real_effective_saved`.
    pub fn setresuid(&mut self, real: u32, effective: u32, saved: u32) -> Result<(), u64> {
        let privileged = self.privileged();
        let ids = set_real_effective_saved([self.uid, self.euid, self.suid], [real, effective, saved], privileged)?;
        self.inspection_blocked |= self.euid != ids[1];
        [self.uid, self.euid, self.suid] = ids;
        Ok(())
    }

    /// setresgid: see `set_real_effective_saved`, with privilege still taken
    /// from the effective user ID.
    pub fn setresgid(&mut self, real: u32, effective: u32, saved: u32) -> Result<(), u64> {
        let privileged = self.privileged();
        let ids = set_real_effective_saved([self.gid, self.egid, self.sgid], [real, effective, saved], privileged)?;
        self.inspection_blocked |= self.egid != ids[1];
        [self.gid, self.egid, self.sgid] = ids;
        Ok(())
    }

    /// setgroups: only a privileged process may replace its supplementary groups.
    pub fn setgroups(&mut self, groups: Arc<Vec<u32>>) -> Result<(), u64> {
        if !self.privileged() {
            return Err(EPERM as u64);
        }
        if groups.len() > NGROUPS_MAX {
            return Err(EINVAL as u64);
        }
        self.groups = groups;
        Ok(())
    }

    /// setreuid: see `set_real_effective`.
    pub fn setreuid(&mut self, real: u32, effective: u32) -> Result<(), u64> {
        let privileged = self.privileged();
        let ids = set_real_effective([self.uid, self.euid, self.suid], real, effective, privileged)?;
        self.inspection_blocked |= self.euid != ids[1];
        [self.uid, self.euid, self.suid] = ids;
        Ok(())
    }

    /// setregid: see `set_real_effective`.
    pub fn setregid(&mut self, real: u32, effective: u32) -> Result<(), u64> {
        let privileged = self.privileged();
        let ids = set_real_effective([self.gid, self.egid, self.sgid], real, effective, privileged)?;
        self.inspection_blocked |= self.egid != ids[1];
        [self.gid, self.egid, self.sgid] = ids;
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
    /// - Inspection is blocked when an effective ID changed, and open again
    ///   after any other exec (PR_SET_DUMPABLE(2const)).
    pub fn after_exec(&self, image: ExecIdentity, shared_fs: bool) -> Self {
        let image = if self.no_new_privs || shared_fs { ExecIdentity::default() } else { image };
        let euid = image.uid.unwrap_or(self.euid);
        let egid = image.gid.unwrap_or(self.egid);
        Self {
            euid,
            suid: euid,
            egid,
            sgid: egid,
            inspection_blocked: (euid, egid) != (self.euid, self.egid),
            ..self.clone()
        }
    }

    /// Whether a program running with these credentials must start in secure
    /// mode (AT_SECURE): its effective identity is not its real one.
    pub fn secure(&self) -> bool {
        self.euid != self.uid || self.egid != self.gid
    }

    /// Whether this process may read `target`'s private state
    /// (`privilege::may_inspect`): root may; otherwise this process's real
    /// user and group must equal each of the target's three, and the target
    /// must have kept its effective IDs at and since exec.
    pub fn may_inspect(&self, target: &ProcessCredentials) -> bool {
        if self.privileged() {
            return true;
        }
        !target.inspection_blocked
            && [target.uid, target.euid, target.suid].iter().all(|&id| id == self.uid)
            && [target.gid, target.egid, target.sgid].iter().all(|&id| id == self.gid)
    }

    /// Whether this process may change `target`'s scheduling priority:
    /// privileged, or its effective user ID is the target's real or effective one.
    pub fn may_renice(&self, target: &ProcessCredentials) -> bool {
        self.privileged() || self.euid == target.uid || self.euid == target.euid
    }
}

/// The setresuid/setresgid rule on `[real, effective, saved]`. A privileged
/// caller may set each to any value. Unprivileged, each new ID must be one of
/// the three current ones, so a program can drop or swap its identities in one
/// call and cannot gain one it does not hold. `KEEP_ID` leaves an ID unchanged.
/// When one ID is refused, the call changes no ID.
fn set_real_effective_saved(old: [u32; 3], new: [u32; 3], privileged: bool) -> Result<[u32; 3], u64> {
    let mut ids = old;
    for (slot, id) in ids.iter_mut().zip(new) {
        if id == KEEP_ID {
            continue;
        }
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
fn set_real_effective(old: [u32; 3], real: u32, effective: u32, privileged: bool) -> Result<[u32; 3], u64> {
    let [old_real, old_effective, old_saved] = old;
    let mut new = old;
    if real != KEEP_ID {
        if !privileged && real != old_real && real != old_effective {
            return Err(EPERM as u64);
        }
        new[0] = real;
    }
    if effective != KEEP_ID {
        if !privileged && effective != old_real && effective != old_effective && effective != old_saved {
            return Err(EPERM as u64);
        }
        new[1] = effective;
    }
    if real != KEEP_ID || (effective != KEEP_ID && effective != old_real) {
        new[2] = new[1];
    }
    Ok(new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(uid: u32, gid: u32) -> ProcessCredentials {
        let mut cred = ProcessCredentials::root();
        (cred.uid, cred.euid, cred.suid, cred.gid, cred.egid, cred.sgid) = (uid, uid, uid, gid, gid, gid);
        cred
    }

    #[test]
    fn setres_takes_only_current_ids_unprivileged() {
        let mut cred = user(10, 20);
        cred.euid = 11;
        cred.suid = 12;
        assert_eq!(cred.setresuid(12, 10, 11), Ok(()));
        assert_eq!((cred.uid, cred.euid, cred.suid), (12, 10, 11));
        assert_eq!(cred.setresuid(13, KEEP_ID, KEEP_ID), Err(EPERM as u64));
        assert_eq!(cred.setresuid(KEEP_ID, 0, KEEP_ID), Err(EPERM as u64));
        assert_eq!((cred.uid, cred.euid, cred.suid), (12, 10, 11));
        assert_eq!(cred.setresgid(20, 20, 21), Err(EPERM as u64));
        let mut root = ProcessCredentials::root();
        assert_eq!(root.setresgid(30, 31, 32), Ok(()));
        assert_eq!(root.setresuid(40, 41, 42), Ok(()));
        assert_eq!((root.uid, root.euid, root.suid, root.gid, root.egid, root.sgid), (40, 41, 42, 30, 31, 32));
    }

    #[test]
    fn setgroups_needs_privilege() {
        let mut cred = user(10, 20);
        assert_eq!(cred.setgroups(Arc::new(alloc::vec![1])), Err(EPERM as u64));
        let mut root = ProcessCredentials::root();
        assert_eq!(root.setgroups(Arc::new(alloc::vec![1, 2])), Ok(()));
        assert_eq!(*root.groups, [1, 2]);
    }

    #[test]
    fn inspection_after_drop_requires_plain_exec() {
        let mut daemon = ProcessCredentials::root();
        daemon.setresgid(6, 6, 6).unwrap();
        daemon.setresuid(5, 5, 5).unwrap();
        let peer = user(5, 6);
        assert!(!peer.may_inspect(&daemon));
        let mut clean = daemon.after_exec(ExecIdentity::default(), false);
        clean.setuid(5).unwrap();
        assert!(peer.may_inspect(&clean));
        let mut group = ProcessCredentials::root();
        group.setuid(5).unwrap();
        group = group.after_exec(ExecIdentity::default(), false);
        group.gid = 6;
        group.setregid(6, 6).unwrap();
        assert!(!peer.may_inspect(&group));
    }

    #[test]
    fn exec_under_no_new_privs_gains_nothing() {
        let set_id = ExecIdentity { uid: Some(0), gid: Some(0) };
        let mut me = user(5, 6);
        assert_eq!((me.after_exec(set_id, false).euid, me.no_new_privs), (0, false));
        me.no_new_privs = true;
        let ran = me.after_exec(set_id, false);
        assert_eq!([ran.uid, ran.euid, ran.suid, ran.gid, ran.egid, ran.sgid], [5, 5, 5, 6, 6, 6]);
        assert!(ran.no_new_privs && !ran.secure() && !ran.inspection_blocked);
        // The same exec from root keeps what root already holds.
        let mut root = ProcessCredentials::root();
        root.no_new_privs = true;
        let ran = root.after_exec(ExecIdentity { uid: Some(5), gid: Some(6) }, false);
        assert_eq!((ran.euid, ran.egid, ran.no_new_privs), (0, 0, true));
        // An effective ID the caller already had stays, and becomes the saved one.
        let mut toggled = user(5, 6);
        (toggled.euid, toggled.no_new_privs) = (7, true);
        let ran = toggled.after_exec(set_id, false);
        assert_eq!((ran.uid, ran.euid, ran.suid), (5, 7, 7));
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
                        [old.uid, old.euid, old.suid] = users;
                        [old.gid, old.egid, old.sgid] = groups;
                        old.groups = Arc::new(alloc::vec![8, 9]);
                        (old.no_new_privs, old.inspection_blocked) = (no_new_privs, blocked);
                        let new = old.after_exec(ExecIdentity { uid, gid }, shared_fs);

                        let withheld = no_new_privs || shared_fs;
                        let [new_users, new_groups] =
                            [one_kind(users, uid, withheld), one_kind(groups, gid, withheld)];
                        assert_eq!([new.uid, new.euid, new.suid], new_users, "{users:?} {uid:?} {flags}");
                        assert_eq!([new.gid, new.egid, new.sgid], new_groups, "{groups:?} {gid:?} {flags}");
                        assert!(Arc::ptr_eq(&new.groups, &old.groups));
                        assert_eq!(new.no_new_privs, no_new_privs);
                        assert_eq!(new.inspection_blocked, new_users[1] != users[1] || new_groups[1] != groups[1]);
                        // getauxval(3), AT_SECURE: an effective ID that is not the real one.
                        assert_eq!(new.secure(), new_users[1] != users[0] || new_groups[1] != groups[0]);
                        // Privilege comes from the file or the old effective ID, never from the real or saved one.
                        let root_file = uid == Some(0) && !withheld;
                        assert!(!new.privileged() || root_file || old.privileged());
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
            let identity = ExecIdentity::of(attrs, false);
            assert_eq!(identity.uid, set_uid.then_some(7), "{mode:o}");
            assert_eq!(identity.gid, (set_gid && group_execute).then_some(8), "{mode:o}");
            assert!(!ExecIdentity::of(attrs, true).any(), "{mode:o} on a nosuid mount");
        }
    }

    #[test]
    fn a_sibling_commit_keeps_each_threads_no_new_privs() {
        for (caller, sibling) in [(true, false), (false, true), (true, true)] {
            let mut changed = ProcessCredentials::root();
            changed.no_new_privs = caller;
            changed.setuid(5).unwrap();
            let mut row = ProcessCredentials::root();
            row.no_new_privs = sibling;
            row.adopt(&changed);
            assert_eq!((row.uid, row.euid, row.suid, row.no_new_privs), (5, 5, 5, sibling));
            assert!(row.inspection_blocked);
        }
    }

    #[test]
    fn inspection_needs_matching_ids_and_no_gain() {
        let me = user(5, 6);
        assert!(me.may_inspect(&user(5, 6)));
        assert!(ProcessCredentials::root().may_inspect(&user(7, 8)));
        let mut other = user(5, 6);
        other.suid = 0;
        assert!(!me.may_inspect(&other));
        let mut group = user(5, 6);
        group.egid = 9;
        assert!(!me.may_inspect(&group));
        let setuid = me.after_exec(ExecIdentity { uid: Some(7), gid: None }, false);
        assert!(setuid.inspection_blocked);
        let mut dropped = setuid.clone();
        dropped.setuid(5).unwrap();
        assert!(!me.may_inspect(&dropped));
        assert!(!me.after_exec(ExecIdentity::default(), false).inspection_blocked);
    }
}
