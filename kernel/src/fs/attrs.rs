//! The attributes an access check reads, whatever filesystem holds the file.
//!
//! A filesystem (ext2 today, the copy-on-write filesystem later) or a virtual
//! node (devfs, procfs) reports these fields, and `permissions::Credentials::may`
//! decides on them alone, so no check depends on how a filesystem stores its inodes.
//! A file with a POSIX ACL (`posix_acl`, acl(5)) says so in `acl`; its check
//! also needs the ACL's entries (`Credentials::may_acl`).

#[path = "ids.rs"]
mod ids;
#[path = "posix_acl.rs"]
pub mod posix_acl;

pub use ids::{Kgid, Kuid};

/// A file's type and permission bits, owner and group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InodeAttrs {
    /// `st_mode`: the file type in bits 12 to 15 and the permission bits below.
    pub mode: u32,
    pub uid: Kuid,
    pub gid: Kgid,
    /// `posix_acl::ACCESS` and `posix_acl::DEFAULT`: the ACLs the file has.
    pub acl: u8,
}

impl InodeAttrs {
    /// The attributes that a filesystem's record holds, its IDs being the first
    /// user namespace's (`Kuid::stored`).
    pub const fn new(mode: u32, uid: u32, gid: u32) -> Self {
        Self::of(mode, Kuid::stored(uid), Kgid::stored(gid))
    }

    pub const fn of(mode: u32, uid: Kuid, gid: Kgid) -> Self {
        Self { mode, uid, gid, acl: 0 }
    }

    /// The same attributes, for a file with the ACLs `acl` marks.
    pub const fn with_acl(self, acl: u8) -> Self {
        Self { acl, ..self }
    }

    /// Whether the file has an access ACL, which a check must read.
    pub const fn has_access_acl(&self) -> bool {
        self.acl & posix_acl::ACCESS != 0
    }

    /// Whether the directory has a default ACL: what it creates inherits that
    /// instead of the creator's umask (acl(5)).
    pub const fn has_default_acl(&self) -> bool {
        self.acl & posix_acl::DEFAULT != 0
    }

    pub const fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }

    pub const fn is_regular(&self) -> bool {
        self.mode & 0o170000 == 0o100000
    }

    pub const fn is_symlink(&self) -> bool {
        self.mode & 0o170000 == 0o120000
    }

    /// Set-user-ID, set-group-ID and sticky bits with the permission bits.
    pub const fn permissions(&self) -> u32 {
        self.mode & 0o7777
    }

    /// A directory any user may create in, whose entries only their owners (or the
    /// directory's owner, or root) may remove: sticky and writable by other users.
    pub const fn is_sticky_world_writable(&self) -> bool {
        self.is_dir() && self.mode & 0o1002 == 0o1002
    }
}

/// The options a mount carries (`/proc/mounts`, statvfs `f_flag`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MountFlags {
    /// The mount refuses writes.
    pub read_only: bool,
    /// Set-user-ID and set-group-ID bits confer no identity at exec.
    pub nosuid: bool,
    /// Device nodes on the mount open no device.
    pub nodev: bool,
    /// The mount refuses exec.
    pub noexec: bool,
    /// A read through the mount leaves the access time as it is.
    pub noatime: bool,
    /// As `noatime`, for directories alone.
    pub nodiratime: bool,
}

impl MountFlags {
    /// statvfs `f_flag` bits (`ST_RDONLY`, `ST_NOSUID`, `ST_NODEV`, `ST_NOEXEC`, `ST_NOATIME`,
    /// `ST_NODIRATIME`).
    pub const fn statvfs_bits(&self) -> u64 {
        (self.read_only as u64) | (self.nosuid as u64) << 1 | (self.nodev as u64) << 2 | (self.noexec as u64) << 3
            | (self.noatime as u64) << 10 | (self.nodiratime as u64) << 11
    }

    /// These flags with the access-time flags of `other`.
    pub const fn with_times_of(self, other: MountFlags) -> Self {
        Self { noatime: other.noatime, nodiratime: other.nodiratime, ..self }
    }

    /// What `/proc/mounts` shows after `options`.
    pub const fn time_options(&self) -> &'static str {
        match (self.noatime, self.nodiratime) {
            (false, false) => "",
            (false, true) => ",nodiratime",
            (true, false) => ",noatime",
            (true, true) => ",noatime,nodiratime",
        }
    }

    /// The option list `/proc/mounts` shows, `rw` or `ro` first.
    pub const fn options(&self) -> &'static str {
        match (self.read_only, self.nosuid, self.nodev, self.noexec) {
            (false, false, false, false) => "rw",
            (false, false, false, true) => "rw,noexec",
            (false, false, true, false) => "rw,nodev",
            (false, false, true, true) => "rw,nodev,noexec",
            (false, true, false, false) => "rw,nosuid",
            (false, true, false, true) => "rw,nosuid,noexec",
            (false, true, true, false) => "rw,nosuid,nodev",
            (false, true, true, true) => "rw,nosuid,nodev,noexec",
            (true, false, false, false) => "ro",
            (true, false, false, true) => "ro,noexec",
            (true, false, true, false) => "ro,nodev",
            (true, false, true, true) => "ro,nodev,noexec",
            (true, true, false, false) => "ro,nosuid",
            (true, true, false, true) => "ro,nosuid,noexec",
            (true, true, true, false) => "ro,nosuid,nodev",
            (true, true, true, true) => "ro,nosuid,nodev,noexec",
        }
    }
}

/// Inode flags, the attributes chattr(1) sets and lsattr(1) lists, read and
/// written with FS_IOC_GETFLAGS and FS_IOC_SETFLAGS (ioctl_iflags(2)). Their
/// values are ext2's `i_flags` bits, which ioctl_iflags(2) says the flags
/// began as: EXT2_IMMUTABLE_FL 0x10, EXT2_APPEND_FL 0x20 and EXT2_NODUMP_FL
/// 0x40 in "The Second Extended File System: Internal Layout" (Poirier),
/// section 3.5, i_flags.
pub mod inode_flags {
    /// errno(3): EPERM, EACCES and EOPNOTSUPP, as their Linux numbers.
    pub const EPERM: i32 = 1;
    pub const EACCES: i32 = 13;
    pub const EOPNOTSUPP: i32 = 95;

    /// FS_IOC_GETFLAGS and FS_IOC_SETFLAGS, `_IOR('f', 1, long)` and
    /// `_IOW('f', 2, long)`, and their 32-bit forms with an `int`, as the
    /// rust-lang libc crate's linux_like bindings give them. Each passes an
    /// `int *` (ioctl_iflags(2)).
    pub const FS_IOC_GETFLAGS: u64 = 0x8008_6601;
    pub const FS_IOC_SETFLAGS: u64 = 0x4008_6602;
    pub const FS_IOC32_GETFLAGS: u64 = 0x8004_6601;
    pub const FS_IOC32_SETFLAGS: u64 = 0x4004_6602;

    /// FS_IOC_FSGETXATTR, `_IOR('X', 31, struct fsxattr)` (xfsctl(3)): the
    /// flags in the encoding of XFS, and the project number.
    pub const FS_IOC_FSGETXATTR: u64 = 0x801c_581f;
    /// FS_IOC_FSSETXATTR, `_IOW('X', 32, struct fsxattr)`.
    pub const FS_IOC_FSSETXATTR: u64 = 0x401c_5820;

    /// FS_IOC_GETVERSION and FS_IOC_SETVERSION, `_IOR('v', 1, long)` and `_IOW('v', 2, long)`,
    /// each with an `int *`, and their 32-bit forms: the number that tells a file from a later
    /// one with the same inode, which lsattr(1) shows as its version.
    pub const FS_IOC_GETVERSION: u64 = 0x8008_7601;
    pub const FS_IOC_SETVERSION: u64 = 0x4008_7602;
    pub const FS_IOC32_GETVERSION: u64 = 0x8004_7601;
    pub const FS_IOC32_SETVERSION: u64 = 0x4004_7602;

    /// FS_IMMUTABLE_FL ('i'): the file's data, attributes, and names stay as
    /// they are, for root too.
    pub const IMMUTABLE: u32 = 0x10;
    /// FS_APPEND_FL ('a'): the file opens for writing only with O_APPEND.
    pub const APPEND: u32 = 0x20;
    /// FS_NODUMP_FL ('d'): dump(8) leaves the file out; the kernel only keeps it.
    pub const NODUMP: u32 = 0x40;
    /// FS_SYNC_FL ('S'): each change to the file is on the disk when the call that made
    /// it returns, as with the mount option sync (`syscall::synced`).
    pub const SYNC: u32 = 8;
    /// FS_DIRSYNC_FL ('D'): so is each change to the directory's names, as with the
    /// mount option dirsync.
    pub const DIRSYNC: u32 = 0x1_0000;
    /// FS_NOATIME_FL ('A'): a read, or a listing of the directory, leaves its access time as it is.
    pub const NOATIME: u32 = 0x80;
    /// The flags BreenFS and ext2 keep. FS_IOC_SETFLAGS refuses the others.
    pub const SUPPORTED: u32 = IMMUTABLE | APPEND | NODUMP | NOATIME | SYNC | DIRSYNC;
    /// The flags only CAP_LINUX_IMMUTABLE sets or clears, and that keep a file's names, links and metadata.
    pub const FIXED: u32 = IMMUTABLE | APPEND;

    /// Whether SYNC or DIRSYNC was seen since the boot, on a file, a directory, or a mount.
    /// Until then no write asks whether its file has it. `note` sees each directory
    /// whose names change, and each file that opens for writing or that truncate(2) names.
    static AT_ONCE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    /// Whether one of these or NOATIME was, which a new file has from its directory.
    static PASSED_ON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

    pub fn note(flags: u32) {
        if flags & (SYNC | DIRSYNC) != 0 {
            AT_ONCE.store(true, core::sync::atomic::Ordering::Relaxed);
        }
        if flags & (SYNC | DIRSYNC | NOATIME) != 0 {
            PASSED_ON.store(true, core::sync::atomic::Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn any_passed_on() -> bool {
        PASSED_ON.load(core::sync::atomic::Ordering::Relaxed)
    }

    /// SYNC and DIRSYNC of a mount as /proc/mounts shows them.
    pub fn mount_options(flags: u32) -> &'static str {
        match (flags & SYNC != 0, flags & DIRSYNC != 0) {
            (false, false) => "",
            (true, false) => ",sync",
            (false, true) => ",dirsync",
            (true, true) => ",sync,dirsync",
        }
    }

    #[inline]
    pub fn any_at_once() -> bool {
        AT_ONCE.load(core::sync::atomic::Ordering::Relaxed)
    }

    /// What a new file, or with `directory` a new directory, has from the directory that it is made in.
    pub fn inherited(parent: u32, directory: bool) -> u32 {
        parent & if directory { SYNC | DIRSYNC | NOATIME } else { SYNC | NOATIME }
    }

    /// The `fsxattr` of a file with `flags`: fsx_xflags, fsx_extsize,
    /// fsx_nextents, fsx_projid, fsx_cowextsize, and padding, with
    /// FS_XFLAG_IMMUTABLE 8, FS_XFLAG_APPEND 0x10, FS_XFLAG_SYNC 0x20, FS_XFLAG_NOATIME 0x40,
    /// and FS_XFLAG_NODUMP 0x80 as Debian 13 shows them. No file here has a project number, so
    /// each is in project 0, as on a Linux file system without project quotas.
    pub fn extended(flags: u32) -> [u32; 7] {
        let xflags = EXTENDED.iter().filter(|(own, _)| flags & own != 0).map(|(_, x)| x).sum();
        [xflags, 0, 0, 0, 0, 0, 0]
    }

    const EXTENDED: [(u32, u32); 5] = [(IMMUTABLE, 8), (APPEND, 0x10), (SYNC, 0x20), (NOATIME, 0x40), (NODUMP, 0x80)];

    /// FS_IOC_FSSETXATTR of `asked` for a file with `flags`: its new flags. DIRSYNC has no bit
    /// there and stays. EOPNOTSUPP for a flag of XFS that no file here has, for hints of an
    /// extent's size, and for a project number, as on ext4 made without project numbers.
    pub fn from_extended(flags: u32, asked: [u32; 7]) -> Result<u32, i32> {
        let [xflags, extent, _, project, shared, ..] = asked;
        let known = EXTENDED.iter().fold(0, |known, (_, x)| known | x);
        if xflags & !known != 0 || (extent, project, shared) != (0, 0, 0) {
            return Err(EOPNOTSUPP);
        }
        Ok(EXTENDED.iter().filter(|(_, x)| xflags & x != 0).fold(flags & DIRSYNC, |new, (own, _)| new | own))
    }

    const O_ACCMODE: u32 = 3;
    const O_TRUNC: u32 = 0o1000;
    const O_APPEND: u32 = 0o2000;

    /// FS_IOC_SETFLAGS from `flags` to `new`: a caller that `owns` the file, or has
    /// CAP_FOWNER, may change flags (ioctl_iflags(2)), and only one with
    /// CAP_LINUX_IMMUTABLE (`fixes`) the fixed ones; EOPNOTSUPP for a flag no filesystem here keeps,
    /// or that only a `directory` has.
    pub fn may_set(flags: u32, new: u32, directory: bool, owns: bool, fixes: bool) -> Result<(), i32> {
        if new & !SUPPORTED != 0 || new & DIRSYNC != 0 && !directory {
            return Err(EOPNOTSUPP);
        }
        if !owns || (!fixes && (flags ^ new) & FIXED != 0) {
            return Err(EPERM);
        }
        note(new);
        Ok(())
    }

    /// open(2) of a file with `flags`: an immutable file opens for reading
    /// only, and an append-only one for writing only with O_APPEND and
    /// without O_TRUNC (ioctl_iflags(2); open(2), EPERM).
    pub fn may_open(flags: u32, open: u32) -> Result<(), i32> {
        let writes = open & O_ACCMODE != 0 || open & O_TRUNC != 0;
        if !writes {
            return Ok(());
        }
        note(flags);
        if flags & IMMUTABLE != 0 || (flags & APPEND != 0 && (open & O_APPEND == 0 || open & O_TRUNC != 0)) {
            return Err(EPERM);
        }
        Ok(())
    }

    /// A change to the file itself other than appending: its metadata, its
    /// size, its names (unlink, rename, link) or its extended attributes.
    pub fn may_change(flags: u32) -> Result<(), i32> {
        if flags & FIXED != 0 { Err(EPERM) } else { Ok(()) }
    }

    /// A write to the contents of a file with `flags`, through a description
    /// that appends (`appending`, O_APPEND) or not, whenever it was opened: an
    /// immutable file takes no write, and an append-only one only appends
    /// (ioctl_iflags(2): no changes to an immutable file's contents, and an
    /// append-only file opens for writing only in append mode).
    pub fn may_write(flags: u32, appending: bool) -> Result<(), i32> {
        if flags & IMMUTABLE != 0 || (flags & APPEND != 0 && !appending) { Err(EPERM) } else { Ok(()) }
    }

    /// utimensat(2) on a file with `flags`. Setting both times to the current
    /// time (`now`: NULL times, or both UTIME_NOW) is EACCES on an immutable
    /// file; any other change is EPERM on an immutable or append-only one.
    pub fn may_set_times(flags: u32, now: bool) -> Result<(), i32> {
        if now {
            if flags & IMMUTABLE != 0 { Err(EACCES) } else { Ok(()) }
        } else {
            may_change(flags)
        }
    }

    /// A change to the entries of a directory with `flags`: an immutable one
    /// refuses each change, and an append-only one refuses a removal.
    pub fn may_edit_entries(flags: u32, removing: bool) -> Result<(), i32> {
        note(flags);
        if flags & IMMUTABLE != 0 || (removing && flags & APPEND != 0) { Err(EPERM) } else { Ok(()) }
    }
}

#[cfg(test)]
mod inode_flag_tests {
    use super::inode_flags::*;

    #[test]
    fn only_owners_change_flags_and_the_fixed_ones_need_a_capability() {
        // With both rights any supported flag may be set; an unsupported one is EOPNOTSUPP.
        assert_eq!(may_set(0, IMMUTABLE | APPEND | NODUMP | SYNC, false, true, true), Ok(()));
        assert_eq!(may_set(0, 0x0001_0000, false, true, true), Err(EOPNOTSUPP));
        assert_eq!(may_set(0, 0x0001_0000, true, true, true), Ok(()));
        assert_eq!(may_set(0, 0x4, true, true, true), Err(EOPNOTSUPP));
        assert_eq!(may_set(0, NOATIME, false, true, false), Ok(()));
        // The owner may change NODUMP, but not IMMUTABLE or APPEND either way.
        assert_eq!(may_set(0, NODUMP, false, true, false), Ok(()));
        assert_eq!(may_set(0, IMMUTABLE, false, true, false), Err(EPERM));
        assert_eq!(may_set(APPEND, 0, false, true, false), Err(EPERM));
        assert_eq!(may_set(APPEND, APPEND | NODUMP, false, true, false), Ok(()));
        // Another user's change is refused, also with CAP_LINUX_IMMUTABLE alone.
        assert_eq!(may_set(0, NODUMP, false, false, false), Err(EPERM));
        assert_eq!(may_set(0, IMMUTABLE, false, false, true), Err(EPERM));
    }

    #[test]
    fn a_fixed_file_opens_for_writing_only_to_append() {
        const O_WRONLY: u32 = 1;
        const O_RDWR: u32 = 2;
        const O_TRUNC: u32 = 0o1000;
        const O_APPEND: u32 = 0o2000;
        for flags in [0, NODUMP] {
            for open in [0, O_WRONLY, O_RDWR | O_APPEND, O_TRUNC] {
                assert_eq!(may_open(flags, open), Ok(()));
            }
        }
        for open in [O_WRONLY, O_RDWR | O_APPEND, O_TRUNC, O_WRONLY | O_APPEND | O_TRUNC] {
            assert_eq!(may_open(IMMUTABLE, open), Err(EPERM), "{open:o}");
        }
        assert_eq!(may_open(IMMUTABLE, 0), Ok(()));
        assert_eq!(may_open(APPEND, O_WRONLY | O_APPEND), Ok(()));
        assert_eq!(may_open(APPEND, O_RDWR | O_APPEND), Ok(()));
        for open in [O_WRONLY, O_RDWR, O_WRONLY | O_APPEND | O_TRUNC] {
            assert_eq!(may_open(APPEND, open), Err(EPERM), "{open:o}");
        }
    }

    #[test]
    fn fixed_files_keep_their_names_and_directories_their_entries() {
        for flags in [IMMUTABLE, APPEND, IMMUTABLE | APPEND] {
            assert_eq!(may_change(flags), Err(EPERM));
            assert_eq!(may_edit_entries(flags, true), Err(EPERM));
        }
        assert_eq!(may_change(NODUMP), Ok(()));
        // An append-only directory takes new names but refuses a removal.
        assert_eq!(may_edit_entries(APPEND, false), Ok(()));
        assert_eq!(may_edit_entries(IMMUTABLE, false), Err(EPERM));
        assert_eq!(may_edit_entries(NODUMP, true), Ok(()));
    }

    #[test]
    fn a_fixed_file_takes_writes_only_as_appends() {
        // A descriptor opened before the flag was set is held to it too.
        for appending in [false, true] {
            assert_eq!(may_write(IMMUTABLE, appending), Err(EPERM));
            assert_eq!(may_write(NODUMP, appending), Ok(()));
        }
        assert_eq!(may_write(APPEND, false), Err(EPERM));
        assert_eq!(may_write(APPEND, true), Ok(()));
    }

    #[test]
    fn an_immutable_file_keeps_its_times() {
        // utimensat(2): EACCES for now (NULL times or both UTIME_NOW),
        // EPERM for any other change.
        assert_eq!(may_set_times(IMMUTABLE, true), Err(EACCES));
        assert_eq!(may_set_times(IMMUTABLE, false), Err(EPERM));
        assert_eq!(may_set_times(APPEND, true), Ok(()));
        assert_eq!(may_set_times(APPEND, false), Err(EPERM));
        assert_eq!(may_set_times(NODUMP, false), Ok(()));
    }
}
