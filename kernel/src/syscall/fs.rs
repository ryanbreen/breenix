//! Filesystem-related syscalls
//!
//! Implements: open, lseek, fstat, getdents64

mod statx;
mod virtual_node;

use alloc::string::String;
use super::held_open::{self, PathOnly};
use super::namespace::{NamespaceFile, NSFS_MAGIC};
use super::open_directory::{self, check_node_open_access, check_open_access, check_open_access_acl, DirectoryOpen};
use crate::ipc::fd_flags::{O_CLOEXEC, O_PATH};
use crate::fs::attrs::{Kgid, Kuid};
use crate::fs::vfs::{held_names::{self, HeldName}, mount_table::MountHold};
use super::SyscallResult;
use crate::fs::notify::{self, rules::{IN_ACCESS, IN_ATTRIB, IN_CLOSE_NOWRITE, IN_CLOSE_WRITE, IN_CREATE, IN_DELETE, IN_MODIFY}, Acted};
use crate::fs::vfs::RenameMode;
use crate::ipc::fd::FdKind;
use core::sync::atomic::{AtomicU64, Ordering};

/// Open flags (POSIX compatible)
pub use super::open_directory::{O_CREAT, O_DIRECTORY, O_EXCL, O_NOATIME, O_NOFOLLOW, O_RDONLY, O_RDWR, O_TRUNC, O_WRONLY};
#[allow(dead_code)] // Part of POSIX open() API
pub const O_APPEND: u32 = 0x400;

/// Linux dirent64 structure for getdents64 syscall
///
/// This is a variable-length structure. The d_name field is actually
/// variable-length and null-terminated. d_reclen is the total size
/// of the structure including padding for 8-byte alignment.
///
/// Note: We don't instantiate this struct directly; instead we write
/// the fields manually to user memory due to the variable-length d_name.
#[repr(C)]
#[allow(dead_code)] // Documentation struct - we write fields manually
pub struct LinuxDirent64 {
    /// Inode number
    pub d_ino: u64,
    /// Offset to next dirent (used as position cookie)
    pub d_off: i64,
    /// Length of this dirent (including d_name and padding)
    pub d_reclen: u16,
    /// File type (DT_*)
    pub d_type: u8,
    // d_name follows immediately after d_type (variable length, null-terminated)
}

/// Size of the fixed part of LinuxDirent64 (before d_name)

// File type constants for d_type field (Linux values)
/// FIFO (named pipe)
#[allow(dead_code)] // Part of dirent API
pub const DT_FIFO: u8 = 1;
/// Character device
#[allow(dead_code)] // Part of dirent API
pub const DT_CHR: u8 = 2;
/// Directory
pub const DT_DIR: u8 = 4;
/// Block device
#[allow(dead_code)] // Part of dirent API
pub const DT_BLK: u8 = 6;
/// Regular file
pub const DT_REG: u8 = 8;
/// Symbolic link
#[allow(dead_code)] // Part of dirent API
pub const DT_LNK: u8 = 10;
/// Socket
#[allow(dead_code)] // Part of dirent API
pub const DT_SOCK: u8 = 12;

/// Seek whence values
pub const SEEK_SET: i32 = 0;
pub const SEEK_CUR: i32 = 1;
pub const SEEK_END: i32 = 2;
// Rust libc Linux constants, lseek(2), and POSIX.1-2024 lseek.
pub const SEEK_DATA: i32 = 3;
pub const SEEK_HOLE: i32 = 4;

/// File type mode constants (POSIX S_IFMT values)
#[allow(dead_code)] // Part of POSIX stat API
pub const S_IFMT: u32 = 0o170000; // File type mask
pub const S_IFSOCK: u32 = 0o140000; // Socket
#[allow(dead_code)] // Part of POSIX stat API
pub const S_IFLNK: u32 = 0o120000; // Symbolic link
pub const S_IFREG: u32 = 0o100000; // Regular file
#[allow(dead_code)] // Part of POSIX stat API
pub const S_IFBLK: u32 = 0o060000; // Block device
#[allow(dead_code)] // Part of POSIX stat API
pub const S_IFDIR: u32 = 0o040000; // Directory
pub const S_IFCHR: u32 = 0o020000; // Character device
pub const S_IFIFO: u32 = 0o010000; // FIFO (pipe)

/// stat structure (Linux x86_64 compatible - 144 bytes)
///
/// x86_64 and aarch64 Linux have different struct stat layouts.
/// x86_64 uses the layout from arch/x86/include/uapi/asm/stat.h (144 bytes).
/// aarch64 uses the generic layout from include/uapi/asm-generic/stat.h (128 bytes).
/// Key differences: field order (nlink/mode swapped), nlink width (u64 vs u32),
/// blksize width (i64 vs i32), and trailing reserved space (24 vs 8 bytes).
///
/// A program reads the IDs of its own user namespace, so what it is given is
/// `Stat<u32, u32>`, which only `shown` and `copy_native_stat` make.
macro_rules! stat {
    ($size:literal, $($before:ident: $first:ty),*; $($after:ident: $last:ty),*) => {
        #[derive(Clone, Copy)]
        #[repr(C)]
        pub struct Stat<U = crate::fs::attrs::Kuid, G = crate::fs::attrs::Kgid> {
            $(pub $before: $first,)*
            pub st_uid: U,
            pub st_gid: G,
            $(pub $after: $last,)*
        }

        const _: () = assert!(core::mem::size_of::<Stat>() == $size);
        const _: () = assert!(core::mem::size_of::<Stat<u32, u32>>() == $size);

        impl<U, G> Stat<U, G> {
            /// Zeros, but for the owner.
            fn of(st_uid: U, st_gid: G) -> Self {
                Self { $($before: Default::default(),)* st_uid, st_gid, $($after: Default::default(),)* }
            }
        }

        impl Stat {
            pub fn zeroed() -> Self {
                Self::of(crate::fs::attrs::Kuid::ROOT, crate::fs::attrs::Kgid::ROOT)
            }

            /// What a process in user namespace `own` reads.
            fn shown(&self, own: &crate::process::user_ns::UserNs) -> Stat<u32, u32> {
                Stat {
                    $($before: self.$before,)*
                    st_uid: own.uid(self.st_uid),
                    st_gid: own.gid(self.st_gid),
                    $($after: self.$after,)*
                }
            }
        }
    };
}

#[cfg(target_arch = "x86_64")]
stat!(144, st_dev: u64, st_ino: u64, st_nlink: u64, st_mode: u32;
    _pad0: u32, st_rdev: u64, st_size: i64, st_blksize: i64, st_blocks: i64,
    st_atime: i64, st_atime_nsec: i64, st_mtime: i64, st_mtime_nsec: i64, st_ctime: i64, st_ctime_nsec: i64,
    _reserved: [i64; 3]);

// Layout from include/uapi/asm-generic/stat.h used by aarch64 Linux.
#[cfg(target_arch = "aarch64")]
stat!(128, st_dev: u64, st_ino: u64, st_mode: u32, st_nlink: u32;
    st_rdev: u64, _pad1: u64, st_size: i64, st_blksize: i32, _pad2: i32, st_blocks: i64,
    st_atime: i64, st_atime_nsec: i64, st_mtime: i64, st_mtime_nsec: i64, st_ctime: i64, st_ctime_nsec: i64,
    _reserved: [u32; 2]);

use crate::fs::permissions::Credentials as FileCredentials;

fn current_file_credentials() -> Result<FileCredentials, u64> {
    FileCredentials::current(false)
}

/// A devfs node's status: its number, device, owner, group, mode, and times.
pub(crate) fn fill_device_stat(stat: &mut Stat, device: crate::fs::devfs::DeviceType, rdev: u64) {
    let attrs = device.attrs();
    fill_times(stat, device.times());
    stat.st_dev = 0xffff0002;
    stat.st_ino = device.inode();
    stat.st_mode = attrs.mode;
    stat.st_uid = attrs.uid;
    stat.st_gid = attrs.gid;
    stat.st_nlink = 1;
    stat.st_rdev = rdev;
    if let Some([accessed, modified, changed]) = crate::fs::devfs::changed::times(device) {
        for (time, sec, nsec) in [
            (accessed, &mut stat.st_atime, &mut stat.st_atime_nsec),
            (modified, &mut stat.st_mtime, &mut stat.st_mtime_nsec),
            (changed, &mut stat.st_ctime, &mut stat.st_ctime_nsec),
        ] {
            if let Some(time) = time {
                (*sec, *nsec) = (time.sec, i64::from(time.nsec));
            }
        }
    }
}

/// What a node that is on no disk starts from, by its name and by a descriptor
/// alike: one that keeps no times shows those of the boot.
fn stat_since_boot() -> Stat {
    let mut stat = Stat::zeroed();
    stat.st_blksize = 4096; // Standard block size
    fill_times(&mut stat, crate::tty::times::since_boot());
    stat
}

fn fill_times(stat: &mut Stat, times: crate::tty::times::Shown) {
    stat.st_atime = times.accessed;
    stat.st_mtime = times.modified;
    stat.st_ctime = times.changed;
}

/// Copy a pathname from userspace and resolve it; `follow` says whether a
/// final symlink is followed.
fn resolve_user(pathname: u64, follow: bool) -> Result<crate::fs::namei::Resolved<alloc::vec::Vec<u8>>, SyscallResult> {
    resolve_user_at(AT_FDCWD, pathname, follow)
}
fn resolve_user_at(
    dirfd: i32,
    pathname: u64,
    follow: bool,
) -> Result<crate::fs::namei::Resolved<alloc::vec::Vec<u8>>, SyscallResult> {
    let path = super::userptr::copy_path_bytes_from_user(pathname).map_err(SyscallResult::Err)?;
    super::metadata::resolve_at(dirfd, &path, follow, &current_file_credentials().map_err(SyscallResult::Err)?)
        .map_err(SyscallResult::Err)
}

/// Copy a pathname from userspace and resolve it to the directory entry an
/// unlink, rmdir or rename acts on.

fn resolve_user_entry_at(
    dirfd: i32,
    pathname: u64,
) -> Result<crate::fs::namei::Resolved<alloc::vec::Vec<u8>>, SyscallResult> {
    let raw = super::userptr::copy_path_bytes_from_user(pathname).map_err(SyscallResult::Err)?;
    let start =
        super::at_path::directory_start(dirfd, raw.starts_with(b"/"), super::metadata::directory)
            .map_err(SyscallResult::Err)?;
    crate::fs::namei::resolve_entry_from(&raw, start, &current_file_credentials().map_err(SyscallResult::Err)?)
        .map_err(SyscallResult::Err)
}

/// Copy a pathname from userspace and resolve it to the directory entry a
/// rename acts on, holding the directory the entry is in.
fn resolve_user_rename_at(
    dirfd: i32,
    pathname: u64,
) -> Result<crate::fs::namei::Resolved<alloc::vec::Vec<u8>>, SyscallResult> {
    let path = super::userptr::copy_path_bytes_from_user(pathname).map_err(SyscallResult::Err)?;
    let start =
        super::at_path::directory_start(dirfd, path.starts_with(b"/"), super::metadata::directory)
            .map_err(SyscallResult::Err)?;
    crate::fs::namei::resolve_rename_from(&path, start, &current_file_credentials().map_err(SyscallResult::Err)?)
        .map_err(SyscallResult::Err)
}

/// Copy a pathname from userspace and resolve it to the name a mkdir,
/// symlink or link creates.
fn resolve_user_create_at(
    dirfd: i32,
    pathname: u64,
) -> Result<crate::fs::namei::Resolved<alloc::vec::Vec<u8>>, SyscallResult> {
    let path = super::userptr::copy_path_bytes_from_user(pathname).map_err(SyscallResult::Err)?;
    super::metadata::resolve_create_at(dirfd, &path, &current_file_credentials().map_err(SyscallResult::Err)?)
        .map_err(SyscallResult::Err)
}

/// Create an absent final name with its VNode and descriptor prepared before
/// publication. A competing creator causes the caller to resolve the path again,
/// including any symlink the other creator installed.
fn sys_open_create(
    resolved: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>,
    flags: u32,
    mode: u32,
    cred: &FileCredentials,
    mut hold: Option<MountHold>,
) -> Result<crate::ipc::fd::FileDescriptor, crate::fs::errno::Errno> {
    use crate::fs::{attrs::InodeAttrs, errno::Errno, vfs::file::OpenFile};
    let parent = resolved.lookup_parent().ok_or(Errno(super::errno::ENOENT))?;
    let fs = &parent.filesystem;
    before_change(&**fs);
    // create_open rechecks the absent terminal name under mutation exclusion.
    let mut entry = None;
    let inherit = core::cell::Cell::new(None);
    crate::fs::vfs::acl::with_acls(&**fs, cred, |acls| {
        fs.create_open(parent.ino, resolved.final_name(), crate::fs::vfs::NodeKind::Regular, &|parent| {
            let gid = super::fifo_policy::check_parent_edit(&parent, cred, None, acls.of(&parent)?)
                .map_err(|e| Errno(e as i32))?;
            let (mode, bits) = super::fifo_policy::creation_mode_in(parent.attrs, mode, cred, gid, false);
            inherit.set(bits);
            Ok(InodeAttrs::of(mode.into(), cred.euid, gid))
        }, &mut |node| {
            node.size.capabilities.made();
            entry = Some((node.ino, prepare_open_descriptor(OpenFile::new(fs.clone(), node.clone()), open_name(resolved,node.ino)?, None, flags, hold.take())?));
            Ok(())
        })
    })?;
    // Made again, the call would find its own file (O_EXCL).
    crate::memory::oom::only_once();
    crate::memory::oom::note_changed();
    // create_open's successful contract calls prepare exactly once.
    let (ino, entry) = entry.expect("create_open did not prepare its descriptor");
    if let Some(bits) = inherit.get() {
        use crate::fs::vfs::acl::{inherit, Created};
        inherit(&**fs, parent.ino, resolved.final_name(), ino, cred.euid, Created::File, bits)?;
    }
    settle_names(parent, Some((ino, false)))?;
    tell_created(resolved, false);
    Ok(entry)
}

/// The names in the directory `parent` have changed, perhaps by `made`, a new file or
/// with true a new directory. It takes the attributes S, D, and A from `parent`, and where
/// they ask for that the change is on the disk when this returns (`synced`).
pub(crate) fn settle_names(parent: &crate::fs::vfs::VNode, made: Option<(u64, bool)>) -> Result<(), crate::fs::errno::Errno> {
    use crate::fs::attrs::inode_flags::{any_at_once, any_passed_on, inherited, DIRSYNC, SYNC};
    if !any_passed_on() {
        return Ok(());
    }
    // The name is there, whatever comes of this.
    crate::memory::oom::only_once();
    let fs = &parent.filesystem;
    if let Some((ino, directory)) = made {
        let own = inherited(fs.getattr(parent.ino)?.flags, directory);
        if own != 0 {
            fs.set_inode_flags(ino, 0, own)?;
        }
    }
    if any_at_once() && super::synced::at_once(&**fs, parent) & (SYNC | DIRSYNC) != 0 {
        fs.fsync(parent, false)?;
    }
    Ok(())
}

/// A file whose size changed is on the disk if it asks for that.
fn settle_size(fs: &dyn crate::fs::vfs::FileSystem, node: &crate::fs::vfs::VNode) -> Result<(), crate::fs::errno::Errno> {
    use crate::fs::attrs::inode_flags::{any_at_once, SYNC};
    if any_at_once() && super::synced::at_once(fs, node) & SYNC != 0 { fs.fsync(node, false) } else { Ok(()) }
}

/// `fs` is about to change something for a call that is made again when it is refused
/// memory (`syscall::again`). One that may have begun when it refuses ends that.
pub(super) fn before_change(fs: &dyn crate::fs::vfs::FileSystem) {
    if !fs.refuses_unchanged() {
        crate::memory::oom::only_once();
    }
}

/// inotify(7): the name that `resolved` found absent is there now.
pub(crate) fn tell_created(resolved: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>, directory: bool) {
    if !notify::wanted(IN_CREATE) {
        return;
    }
    if let crate::fs::namei::Target::User { mount, parent: Some(parent), .. } = resolved.target {
        notify::user_entry(mount, parent, resolved.final_name(), directory, IN_CREATE);
    } else if let Some(parent) = resolved.entry_dir().or(resolved.lookup_parent()) {
        notify::entry(parent.mount, parent.ino, resolved.final_name(), directory, IN_CREATE);
    }
}

/// Tell inotify(7)'s watches of `event` on the file at `resolved`, once a call on it
/// has succeeded.
pub(super) fn tell_at(
    result: SyscallResult, resolved: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>, event: u32,
) -> SyscallResult {
    if notify::wanted(event) && matches!(result, SyscallResult::Ok(_)) {
        notify::resolved(resolved, event);
    }
    result
}

/// st_dev and st_ino of a generated file, and whether it is a directory.
pub(crate) fn generated_identity(path: &str) -> Option<(u64, u64, bool)> {
    let stat = virtual_node::stat(path).ok()?;
    Some((stat.st_dev, stat.st_ino, stat.st_mode & S_IFMT == S_IFDIR))
}

fn open_name(
    r: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>,
    ino: u64,
) -> Result<Option<alloc::sync::Arc<HeldName>>, crate::fs::errno::Errno> {
    r.mount().zip(r.device()).map(|(mount, device)| HeldName::new(mount.0, device, ino, r.parent, r.final_name())).transpose()
}

/// The regular file `path` names, open to read and write, for swapon(2) and
/// swapoff(2); EINVAL for a file of another kind.
pub(crate) fn open_regular(path: &[u8]) -> Result<crate::ipc::fd::FileDescriptor, u64> {
    use super::errno::{EINVAL, ENOENT, EROFS};
    use crate::fs::{namei::Target, vfs::{file::OpenFile, mount, names, NodeKind}};
    let cred = current_file_credentials()?;
    let found = super::metadata::resolve_at(AT_FDCWD, path, true, &cred)?;
    match found.target {
        Target::Absent { .. } => return Err(ENOENT as u64),
        Target::Inode { file_type: NodeKind::Regular, .. } => {}
        _ => return Err(EINVAL as u64),
    }
    let hold = mount::hold(found.mount().ok_or(EINVAL as u64)?.0, true)?;
    let (fs, node) = names::target(&found)?;
    if hold.flags().read_only || !hold.writes() || fs.read_only()? {
        return Err(EROFS as u64);
    }
    let name = open_name(&found, node.ino)?;
    Ok(prepare_open_descriptor(OpenFile::new(fs, node), name, None, O_RDWR, Some(hold))?)
}

/// Allocate the open description before any namespace or size mutation.
pub(crate) fn prepare_open_descriptor(
    open: crate::fs::vfs::file::OpenFile,
    name: Option<alloc::sync::Arc<HeldName>>,
    directory_mount: Option<usize>,
    flags: u32,
    hold: Option<MountHold>,
) -> Result<crate::ipc::fd::FileDescriptor, crate::fs::errno::Errno> {
    use crate::fs::errno::Errno;
    use crate::ipc::fd::{FileDescriptor, RegularFile};
    use alloc::sync::Arc;
    let inode_num = open.node.ino;
    let mount_id = open.node.mount;
    // Write access to a running image is refused (ETXTBSY, docs/plans/
    // e3-page-cache.md 10.3), before O_TRUNC can change it.
    let writes = directory_mount.is_none() && (flags & 3 != O_RDONLY || flags & O_TRUNC != 0);
    let writer = match writes {
        true => Some(open.node.map.open_writer().inspect_err(|_| {
            log::warn!("ETXTBSY: write-open of a running image refused (ino {})", inode_num);
        })?),
        false => None,
    };
    let kind = if let Some(namespace_mount) = directory_mount {
        FdKind::Directory(open_directory::prepare(open, namespace_mount)?)
    } else {
        FdKind::RegularFile(Arc::try_new(RegularFile {
            writes,
            closes: if flags & 3 == O_RDONLY { IN_CLOSE_NOWRITE } else { IN_CLOSE_WRITE },
            quiet: core::sync::atomic::AtomicBool::new(notify::wanted(notify::ANY)),
            name,
            open,
            inode_num,
            mount_id,
            position: crate::ipc::sleep_mutex::SleepMutex::new(0),
            readahead: crate::sync::SpinLock::new(crate::memory::readahead::Readahead::new()),
        }).map_err(|_| Errno(super::errno::ENOMEM))?)
    };
    let entry = FileDescriptor::try_opened(kind, flags).map(|entry| entry.on_mount(hold))
        .map_err(|e| Errno(e as i32))?;
    if let Some(writer) = writer {
        entry.hold_writer(writer);
    }
    Ok(entry)
}

/// A descriptor slot held in the calling thread's table for an open that
/// changes the disk (O_CREAT, O_TRUNC) before it installs the descriptor. No
/// other allocation takes the slot meanwhile, a thread sharing the table
/// (CLONE_FILES) included, so the install cannot fail with EMFILE or need
/// memory after the disk has changed. A slot not installed is given back when
/// this is dropped, which must not happen while PROCESS_MANAGER is held.
struct ReservedSlot {
    thread_id: u64,
    fd: i32,
}

impl ReservedSlot {
    /// Distinguish a full table from allocation failure.
    fn take() -> Result<Self, u64> {
        let thread_id = crate::task::scheduler::current_thread_id().ok_or(3u64)?;
        let fd = crate::process::with_process_manager(|manager| {
            let (_, process) = manager.find_process_by_thread_mut(thread_id).ok_or(3u64)?;
            process.fd_table.try_reserve_slot().map_err(|errno| errno as u64)
        })
        .ok_or(3u64)??;
        Ok(Self { thread_id, fd })
    }

    /// Install `entry` in the held slot of `table`, the calling thread's,
    /// under PROCESS_MANAGER.
    fn install(
        self,
        table: &mut crate::ipc::fd::FdTable,
        entry: crate::ipc::fd::FileDescriptor,
    ) -> Result<i32, i32> {
        let fd = self.fd;
        core::mem::forget(self);
        table.install_reserved(fd, entry)
    }
}

impl Drop for ReservedSlot {
    fn drop(&mut self) {
        let (thread_id, fd) = (self.thread_id, self.fd);
        crate::process::with_process_manager(|manager| {
            if let Some((_, process)) = manager.find_process_by_thread_mut(thread_id) {
                process.fd_table.release_reserved(fd);
            }
        });
    }
}

/// Install `entry` in the calling thread's `table`: in the slot `reserved`
/// holds, or in the lowest free one.
fn install_descriptor(
    table: &mut crate::ipc::fd::FdTable,
    reserved: Option<ReservedSlot>,
    entry: crate::ipc::fd::FileDescriptor,
    opened: &mut Acted,
) -> Result<i32, i32> {
    opened.on(&entry);
    // Both devfs opens and permission-checked /proc/pid/fd reopens install
    // fresh descriptions here. Descriptor copies share the cursor.
    if matches!(entry.kind, FdKind::Device(crate::fs::devfs::DeviceType::Kmsg)) {
        crate::fs::devfs::kmsg::open(&entry.open_description().stream_cursor);
    }
    if matches!(entry.kind, FdKind::Device(crate::fs::devfs::DeviceType::Rtc)) {
        crate::time::rtc_tick::open(&entry.open_description().alarms_told);
    }
    match reserved {
        Some(slot) => slot.install(table, entry),
        None => table.alloc_with_entry(entry),
    }
}

/// # Arguments
/// * `pathname` - Path to the file (userspace pointer)
/// * `flags` - Open flags (O_RDONLY, O_WRONLY, O_RDWR, O_DIRECTORY, etc.)
/// * `mode` - File creation mode (if O_CREAT)
///
/// # Returns
/// File descriptor on success, negative errno on failure
pub fn sys_open(pathname: u64, flags: u32, mode: u32) -> SyscallResult {
    sys_open_from(AT_FDCWD, pathname, flags, mode, 0)
}
/// open(2), which tells inotify(7)'s watches of the open when there are any. `resolve`
/// is that of openat2(2).
pub(super) fn sys_open_from(dirfd: i32, pathname: u64, flags: u32, mode: u32, resolve: u32) -> SyscallResult {
    let (mut place, mut opened) = (None, Acted::new(notify::ANY));
    let result = open_from(dirfd, pathname, (flags, mode, resolve), &mut place, &mut opened);
    if notify::wanted(notify::ANY) && flags & O_PATH == 0 {
        if let SyscallResult::Ok(_) = result {
            let (place, made) = match place {
                Some((place, made)) => (Some(place), made),
                None => (None, true),
            };
            if let (Some(place), true) = (&place, made) {
                place.tell_name(IN_CREATE);
            }
            notify::opened(&opened, place, flags & O_TRUNC != 0 && !made);
        }
    }
    result
}

/// open(2). While anything is watched, `place` becomes where the file is and whether
/// this call makes it. A file made on a disk or by a program is not in it: its
/// directory hears of it here. `opened` keeps the open file.
fn open_from(
    dirfd: i32, pathname: u64, (flags, mode, resolve): (u32, u32, u32), place: &mut Option<(notify::Place, bool)>,
    opened: &mut Acted,
) -> SyscallResult {
    use super::errno::{EACCES, EEXIST, EISDIR, ELOOP, ENOENT, ENOTDIR};
    use crate::fs::namei::Target;
    use crate::ipc::fd::FileDescriptor;
    use crate::fs::{errno::Errno, vfs::{names, FileSystem, NodeKind, file::OpenFile}};

    // Discard creation, truncation and access modes before choosing the
    // lookup strategy. O_PATH | O_NOFOLLOW retains the link itself.
    let flags = if flags & O_PATH != 0 {
        flags & (O_PATH | O_CLOEXEC | O_DIRECTORY | O_NOFOLLOW)
    } else {
        flags
    };
    let want_creat = (flags & O_CREAT) != 0;
    let want_excl = (flags & O_EXCL) != 0;
    // O_NOFOLLOW, and O_CREAT with O_EXCL, act on a final symlink itself.
    let follow = open_directory::follows_final(flags);
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut whole = crate::profile::Lap::start();
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();
    let mut inline = [0; super::user_path::RUN];
    let raw = match super::userptr::copy_path_inline_from_user(pathname, &mut inline) {
        Ok(path) => path,
        Err(e) => return SyscallResult::Err(e),
    };
    let mut cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    cred.resolve = resolve;
    // The walk's directory opens, by absolute pathname, timed by piece.
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let profiled = !want_creat && flags & O_DIRECTORY != 0 && raw.starts_with(b"/");
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut piece = |slot: usize| if profiled { lap.lap(slot) };
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    piece(crate::profile::WORK_OD_COPY);
    // Bound namespace contention so the syscall returns to signal delivery.
    use crate::fs::vfs::open_retries::OpenRetries;
    let mut retries = OpenRetries::new();
    // An O_CREAT open first lets a final name the pathname cache misses
    // resolve as absent, so the create checks the name once, under the
    // filesystem's exclusion; after an EEXIST it resolves with a full lookup.
    let mut probe = want_creat && !want_excl && flags & O_DIRECTORY == 0;
    loop {
        // The mount table this attempt's walk and its hold must both see.
        let topology = crate::fs::vfs::path_cache::topology();
        let resolved = if !want_creat && flags & O_DIRECTORY != 0 {
            let start = match super::metadata::directory_open_start_at(dirfd, &raw, &cred) {
                Ok(start) => start,
                Err(error) => return SyscallResult::Err(error),
            };
            match open_directory::resolve(&raw, flags, start, &cred, topology) {
                Ok(DirectoryOpen::FromDescriptor { node, mount }) => {
                    let open = OpenFile::new(node.filesystem.clone(), node);
                    return match prepare_open_descriptor(open, None, Some(mount.0), flags, None) {
                        Ok(entry) => sys_open_install(None, entry, opened),
                        Err(error) => SyscallResult::Err(error.into()),
                    };
                }
                Ok(DirectoryOpen::Walked(resolved)) => Ok(resolved),
                Err(error) => Err(error),
            }
        } else {
            let resolve = if want_creat && want_excl {
                super::metadata::resolve_attrs_at
            } else if probe {
                super::metadata::resolve_open_create_at
            } else {
                super::metadata::resolve_at
            };
            resolve(dirfd, &raw, follow, &cred)
        };
        let mut resolved = match resolved {
            Ok(r) => r,
            Err(e) => return SyscallResult::Err(e),
        };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        piece(crate::profile::WORK_OD_RESOLVE);
        if notify::wanted(notify::ANY) {
            *place = notify::place(&resolved).map(|place| (place, false));
        }
        if let Some(fd) = resolved.held {
            if let Some(device) = held_device(&fd) {
                if want_creat && want_excl {
                    return SyscallResult::Err(EEXIST as u64);
                }
                if flags & O_DIRECTORY != 0 {
                    return SyscallResult::Err(ENOTDIR as u64);
                }
                if flags & O_PATH != 0 {
                    return match held_open::path_only(fd, flags) {
                        Ok(entry) => sys_open_install(None, entry, opened),
                        Err(errno) => SyscallResult::Err(errno),
                    };
                }
                if fd.mount_flags().nodev {
                    return SyscallResult::Err(EACCES as u64);
                }
                let on = fd.mount().map(|held| (None, held.again()));
                return handle_devfs_open(device, flags, on, None, opened);
            }
            let slot = match ReservedSlot::take() {
                Ok(slot) => slot,
                Err(errno) => return SyscallResult::Err(errno),
            };
            return match reopen_held(fd, flags, &cred) {
                Ok(entry) => sys_open_install(Some(slot), entry, opened),
                Err(errno) => SyscallResult::Err(errno),
            };
        }
        let mut on = resolved.take_use();
        let path = resolved.virtual_path().unwrap_or("");

        let directory_mount = match resolved.target {
            Target::Inode { mount, file_type: NodeKind::Directory, .. } => Some(mount.0),
            _ => None,
        };
        // A regular file opened for writing is a writer of its mount, and any
        // open file keeps the mount busy, with the use that the walk had of it. A directory's
        // open pins it itself.
        let special = matches!(resolved.target, Target::Inode { file_type, .. } if file_type != NodeKind::Regular);
        let writes = !special && (flags & 3 != O_RDONLY || flags & O_TRUNC != 0);
        let held = if resolved.mount().is_some() && directory_mount.is_none() { on.take() } else { None };
        let hold = held.map(|on| crate::fs::vfs::mount::hold_on(on, writes));
        // The mount a virtual directory is entered through, which can have gone
        // from under a directory held there.
        let through = resolved.virtual_mount.and_then(|mount| {
            // A device is written elsewhere, whatever its mount is.
            let writes = flags & 3 != O_RDONLY && flags & O_PATH == 0 && virtual_node::is_regular(path);
            crate::fs::vfs::mount::hold(mount, writes).ok()
        });
        // A mount edit since the walk began could pair the walk's target with
        // another revision of the table; resolve again before acting.
        // These retries have their own budget, and once it is spent the
        // attempt acts as main's did, without this check: mount churn alone
        // cannot end the open in EAGAIN or spend a create race's attempts
        // (DEV-234(2)).
        if retries.retry_topology(crate::fs::vfs::path_cache::topology() != topology) {
            continue;
        }
        // mount(2), MS_RDONLY.
        let refuses_writes = hold.as_ref().is_some_and(|held| held.flags().read_only || writes && !held.writes());

        log::debug!(
            "sys_open: path={}, flags={:#x}, mode={:#o}",
            path,
            flags,
            mode
        );

        if resolved.target == Target::Virtual {
            if let Err(errno) = crate::fs::procfs::authorize(path) {
                return SyscallResult::Err(errno);
            }
            if flags & O_PATH != 0 {
                let Ok(path) = String::from_utf8(resolved.name) else {
                    return SyscallResult::Err(ENOENT as u64);
                };
                return match PathFile::lookup(path) {
                    Ok(file) if flags & O_DIRECTORY != 0 && file.kind != S_IFDIR => {
                        SyscallResult::Err(ENOTDIR as u64)
                    }
                    Ok(file) => install_path(file, flags, None, through.as_ref(), opened),
                    Err(e) => SyscallResult::Err(e),
                };
            }
            if flags & O_DIRECTORY != 0 {
                let stat = match virtual_node::stat(path) {
                    Ok(stat) => stat,
                    Err(e) => return SyscallResult::Err(e),
                };
                if stat.st_mode & S_IFMT != S_IFDIR {
                    return SyscallResult::Err(ENOTDIR as u64);
                }
            }
            if !follow && (crate::fs::devfs::links::lookup(path).is_some()
                || (path.starts_with("/proc/") && crate::fs::procfs::link_owner(path).is_some())
                || crate::fs::procfs::sysfs::link_target(path).is_some())
            {
                return SyscallResult::Err(if want_creat && want_excl { EEXIST } else { ELOOP } as u64);
            }
            let refused = through.as_ref().map_or(Ok(()), |held| virtual_node::may_open_on(path, flags, held.flags()));
            if let Err(errno) = refused {
                return SyscallResult::Err(errno);
            }
            if notify::wanted(notify::ANY) && place.is_none() {
                *place = Some((notify::Place::generated(path.as_bytes(), false), true));
            }
            return open_virtual(path, flags, mode, through.as_ref(), opened);
        }

        if let Target::User { mount, node, parent } = resolved.target {
            // Reserve before creating/truncating, with no PM guard across daemon I/O.
            let reserved = match ReservedSlot::take() {
                Ok(slot) => slot,
                Err(errno) => return SyscallResult::Err(errno),
            };
            if node == 0 && resolved.trailing_slash { return SyscallResult::Err(ENOENT as u64); }
            let name = resolved.final_name();
            let prepared = match FileDescriptor::prepare_open(flags) {
                Ok(entry) => entry,
                Err(errno) => return SyscallResult::Err(errno),
            };
            let hold = on.take().map(|on| crate::fs::vfs::mount::hold_on(on, flags & 3 != O_RDONLY));
            let file = match crate::fs::ufs::file::UfsFile::open(mount, node, parent, name, flags, mode, &cred) {
                Ok(file) => file,
                Err(e) => return SyscallResult::Err(e),
            };
            if notify::wanted(notify::ANY) && node == 0 {
                tell_created(&resolved, false);
                let own = notify::Key::user(file.mount, file.node);
                *place = Some((notify::Place::made(own, parent.map(|parent| notify::Key::user(mount, parent)), name), false));
            }
            let entry = prepared.finish(FdKind::Ipc(file)).on_mount(hold);
            return sys_open_install(Some(reserved), entry, opened);
        }

        if want_creat && want_excl && matches!(resolved.target, Target::Inode { .. }) {
            return SyscallResult::Err(EEXIST as u64);
        }
        let needs_write = matches!(resolved.target, Target::Absent { .. }) && want_creat
            || flags & O_TRUNC != 0;
        let reserved = if needs_write {
            match ReservedSlot::take() {
                Ok(slot) => Some(slot),
                Err(errno) => return SyscallResult::Err(errno),
            }
        } else { None };

        if matches!(resolved.target, Target::Absent { .. }) {
            if !want_creat { return SyscallResult::Err(ENOENT as u64); }
            if resolved.trailing_slash { return SyscallResult::Err(EISDIR as u64); }
            if flags & O_DIRECTORY != 0 { return SyscallResult::Err(ENOTDIR as u64); }
            let created = match refuses_writes {
                true => Err(Errno(super::errno::EROFS)),
                false => sys_open_create(&resolved, flags, mode, &cred, hold),
            };
            let entry = match created {
                Ok(entry) => entry,
                // The probe's absent name may exist: look it up
                // (OpenRetries::retry_probe says when).
                Err(error) if OpenRetries::retry_probe(&mut probe, error) => continue,
                Err(Errno(EEXIST)) if !want_excl && retries.retry_race() => continue,
                Err(Errno(EEXIST)) if !want_excl => {
                    return SyscallResult::Err(super::errno::EAGAIN as u64);
                }
                Err(error) => return SyscallResult::Err(error.into()),
            };
            return sys_open_install(reserved, entry, opened);
        }

        let (fs, node) = match names::target(&resolved) {
            Ok(open) => open,
            Err(error) => return SyscallResult::Err(error.into()),
        };
        let attrs = match resolved.terminal_attrs.map(|(_, attrs)| Ok(attrs))
            .unwrap_or_else(|| fs.getattr(node.ino)) {
            Ok(attrs) => attrs,
            Err(error) => return SyscallResult::Err(error.into()),
        };
        let is_dir = attrs.kind == NodeKind::Directory;
        let is_reg = attrs.kind == NodeKind::Regular;
        if flags & O_PATH != 0 && !is_dir {
            if flags & O_DIRECTORY != 0 { return SyscallResult::Err(ENOTDIR as u64); }
            let name = match is_reg.then(|| open_name(&resolved, node.ino)).transpose() {
                Ok(name) => name.flatten(),
                Err(error) => return SyscallResult::Err(error.into()),
            };
            // Keep the VNode for live fstat without opening a FIFO or device.
            let file = PathFile { kind: 0, path: String::new(), node: virtual_node::SyntheticNode::Named, name };
            return install_path(file, flags, hold.map(|held| (Some(node), held)), None, opened);
        }
        if let Err(errno) = open_directory::check_kind(attrs.kind, flags) { return SyscallResult::Err(errno); }
        if is_reg && (flags & 3 != O_RDONLY || flags & O_TRUNC != 0) {
            match fs.read_only() {
                Ok(false) if !refuses_writes => {},
                Ok(_) => return SyscallResult::Err(super::errno::EROFS as u64),
                Err(error) => return SyscallResult::Err(error.into()),
            }
        }
        if let Err(error) = check_node_open_access(&*fs, node.ino, attrs.attrs, flags, &cred) { return SyscallResult::Err(error); }
        if let Err(error) = crate::fs::attrs::inode_flags::may_open(attrs.flags, flags) { return SyscallResult::Err(error as u64); }

        if attrs.kind == NodeKind::Fifo {
            let Some(handle) = resolved.handle().cloned() else { return SyscallResult::Err(super::errno::EIO as u64); };
            let entry = match crate::ipc::fifo::FIFO_REGISTRY.get_or_create(handle) {
                Ok(entry) => entry,
                Err(error) => return SyscallResult::Err(error as u64),
            };
            return handle_fifo_open(path, flags, entry, hold, reserved, opened);
        }
        if matches!(attrs.kind, NodeKind::CharDevice | NodeKind::BlockDevice | NodeKind::Socket) {
            // mount(2), MS_NODEV; open(2), EACCES.
            if attrs.kind != NodeKind::Socket && hold.as_ref().is_some_and(|held| held.flags().nodev) {
                return SyscallResult::Err(EACCES as u64);
            }
            if attrs.kind != NodeKind::CharDevice { return SyscallResult::Err(6); }
            return match crate::fs::devfs::lookup_by_rdev(attrs.rdev) {
                Some(device) => handle_devfs_open(&device.device_type.name(), flags,
                    hold.map(|held| (resolved.handle().cloned(), held)), reserved, opened),
                None => SyscallResult::Err(6),
            };
        }
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        piece(crate::profile::WORK_OD_CHECK);
        // The profiler names the images a dynamic loader maps from this file.
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        if is_reg {
            crate::profile::note_name(node.mount, node.ino, &raw);
        }
        let name = match resolved.mount().filter(|_| is_reg) {
            Some(mount) => match HeldName::owned(mount.0, node.mount, node.ino, resolved.parent, resolved.name) {
                Ok(name) => Some(name),
                Err(e) => return SyscallResult::Err(e.into()),
            },
            None => None,
        };
        let entry = match prepare_open_descriptor(
            OpenFile::new(fs, node),
            name,
            directory_mount,
            flags,
            hold,
        ) {
            Ok(entry) => entry,
            Err(error) => return SyscallResult::Err(error.into()),
        };
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        piece(crate::profile::WORK_OD_PREPARE);
        if let (FdKind::RegularFile(file), true) = (&entry.kind, flags & O_TRUNC != 0) {
            before_change(file.open.fs.as_ref());
            if let Err(error) = crate::fs::vfs::capability::end(&file.open.node) {
                return SyscallResult::Err(error.into());
            }
            if let Err(error) = FileSystem::resize(file.open.fs.as_ref(), &file.open.node, 0, cred.clears_set_id(), &|_| Ok(())) {
                return SyscallResult::Err(error.into());
            }
            crate::memory::oom::only_once();
            if let Err(error) = settle_size(file.open.fs.as_ref(), &file.open.node) {
                return SyscallResult::Err(error.into());
            }
        }
        let installed = sys_open_install(reserved, entry, opened);
        #[cfg(all(target_arch = "aarch64", feature = "profile"))]
        if profiled {
            piece(crate::profile::WORK_OD_INSTALL);
            whole.lap(crate::profile::WORK_OPEN_DIR_ABS);
        }
        return installed;
    }
}

/// Open the entry a virtual filesystem looks up as `path`. Its new description has
/// the mount `through` it was entered by before a descriptor shows it: that places
/// a directory for fchdir and openat, which has no `..` without it, and a change of
/// what is open asks it (`FileDescriptor::may_change`).
fn open_virtual(
    path: &str, flags: u32, mode: u32, through: Option<&MountHold>, opened: &mut Acted,
) -> SyscallResult {
    // An object of these that is made or emptied here stays so.
    if flags & (O_CREAT | O_TRUNC) != 0 {
        crate::memory::oom::only_once();
    }
    if let Some(result) = crate::ipc::mqueue::dev::open_path(path, flags, mode, through, opened) {
        return result;
    }
    if let Some(result) = crate::ipc::shmem::open_path(path, flags, mode, through, opened) {
        return result;
    }
    let on = || through.map(|held| (None, held.same()));
    // The nodes use the same read-only, per-open snapshot and directory machinery
    // as procfs, also under /dev/bus. A USB device's is a device.
    match crate::fs::procfs::bus::lookup(path) {
        Some(crate::fs::procfs::bus::Node::Descriptors(address)) => return open_usb(address, flags, on(), opened),
        Some(_) => return handle_procfs_open(path, flags, through, opened),
        None => {}
    }
    match path {
        "/dev" => return handle_devfs_directory_open(flags, through, opened),
        "/dev/pts" => return handle_devpts_directory_open(flags, through, opened),
        _ => {}
    }
    if let Some(folder) = crate::fs::devfs::entries::folder(path) {
        return open_folder(folder, flags, through, opened);
    }
    // open(2), EINVAL: "The filesystem does not support the O_DIRECT flag." Of
    // the virtual files, a disk's node alone does.
    let direct = flags & crate::ipc::fd::status_flags::O_DIRECT != 0;
    if let Some(device_name) = path.strip_prefix("/dev/") {
        if direct && crate::fs::devfs::disks::lookup(device_name).is_none() {
            return SyscallResult::Err(super::errno::EINVAL as u64);
        }
        return handle_devfs_open(device_name, flags, on(), None, opened);
    }
    if direct {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    handle_procfs_open(path, flags, through, opened)
}

/// Open a USB device's node (`drivers::usbfs`) for root, and one that is a reader for
/// smart cards for the seat's owner too.
fn open_usb(
    address: u8, flags: u32, on: Option<crate::ipc::fd::MountedNode>, opened: &mut Acted,
) -> SyscallResult {
    if flags & O_DIRECTORY != 0 {
        return SyscallResult::Err(super::errno::ENOTDIR as u64);
    }
    let admission = match current_file_credentials() {
        Ok(cred) => crate::fs::devfs::seat::admit(&cred),
        Err(errno) => return SyscallResult::Err(errno),
    };
    let Some(admission) = admission else { return SyscallResult::Err(super::errno::EACCES as u64) };
    match crate::drivers::usbfs::File::open(address, admission, flags & 3 != O_RDONLY) {
        Ok(object) => install_object(object, flags, on, None, opened),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

// A metadata-only description. Native files use the descriptor's namespace
// inode, synthetic files retain the identity seen during lookup.
struct PathFile {
    kind: u32,
    node: virtual_node::SyntheticNode,
    path: String,
    /// What a regular file on a disk was opened by.
    name: Option<alloc::sync::Arc<HeldName>>,
}

impl PathFile {
    fn lookup(path: String) -> Result<Self, u64> {
        let (stat, node) = virtual_node::lookup(&path)?;
        Ok(Self { kind: stat.st_mode & S_IFMT, node, path, name: None })
    }

    fn current_stat(&self) -> Result<Stat, u64> {
        self.node.current_stat(&self.path)
    }
}

impl core::fmt::Debug for PathFile {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("PathFile")
    }
}

impl crate::ipc::object::IpcFile for PathFile {
    fn as_any(&self) -> &dyn core::any::Any { self }
    // Like UfsFile, fstat uses the fallible metadata path below.
    fn fill_stat(&self, stat: &mut Stat) { stat.st_mode = self.kind; }
    fn virtual_directory(&self) -> Option<&str> {
        (self.kind == S_IFDIR).then_some(self.path.as_str())
    }
}

/// `fill_stat` of an open object, and of a name that is held by O_PATH.
pub(crate) fn named_stat(object: &dyn crate::ipc::object::IpcFile, stat: &mut Stat) {
    match object.as_any().downcast_ref::<PathFile>().map(PathFile::current_stat) {
        Some(Ok(now)) => *stat = now,
        Some(Err(_)) => {}
        None => object.fill_stat(stat),
    }
}

/// The inode and the name of the regular file `fd` is open on, with O_PATH
/// (<fcntl.h>'s O_EXEC) too. Its link in /proc/<pid>/fd leads to them.
pub(crate) fn regular_file(
    fd: &crate::ipc::fd::FileDescriptor,
) -> Option<(&alloc::sync::Arc<crate::fs::vfs::VNode>, Option<&alloc::sync::Arc<HeldName>>)> {
    match &fd.kind {
        FdKind::RegularFile(file) => Some((&file.open.node, file.name.as_ref())),
        FdKind::Ipc(object) => {
            let name = object.as_any().downcast_ref::<PathFile>()?.name.as_ref()?;
            Some((fd.namespace_node.as_ref()?, Some(name)))
        }
        _ => None,
    }
}

/// The mount whose root `fd` is open on.
pub(crate) fn shows_root(fd: &crate::ipc::fd::FileDescriptor) -> Option<usize> {
    use crate::fs::vfs::mount as registry;
    if let FdKind::Directory(directory) = &fd.kind {
        let (mount, ino) = {
            let directory = directory.lock();
            (directory.namespace_mount, directory.open.node.ino)
        };
        return (registry::root_inode(mount) == Some(ino)).then_some(mount);
    }
    let id = fd.mount()?.id();
    if let Some(top) = registry::virtual_top(id) {
        let held = PathOnly::held(&fd.kind).unwrap_or(fd);
        let path = match &held.kind {
            FdKind::Ipc(object) => object.as_any().downcast_ref::<PathFile>().map(|file| file.path.as_str()),
            _ => None,
        };
        return (path.or_else(|| held.kind.virtual_directory()) == Some(top)).then_some(id);
    }
    if registry::object(id).is_some() {
        return Some(id);
    }
    let node = regular_file(fd).map(|(node, _)| node).or(fd.namespace_node.as_ref())?;
    (registry::root_inode(id) == Some(node.ino)).then_some(id)
}

/// A descriptor for O_PATH of what `fd` is open on.
pub(super) fn reopen_path_only(fd: i32, cloexec: u32, cred: &FileCredentials) -> Result<u64, u64> {
    let entry = reopen_held(super::metadata::descriptor_entry(fd)?, O_PATH | cloexec, cred)?;
    installed(sys_open_install(None, entry, &mut Acted::new(notify::ANY)))
}

/// A descriptor for O_PATH of the directory `at`.
pub(super) fn open_directory_path(
    at: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>, cloexec: u32,
) -> Result<u64, u64> {
    use crate::fs::vfs::{file::OpenFile, mount as registry, names};
    let flags = O_PATH | cloexec;
    let entry = match at.virtual_path() {
        Some(path) => {
            let file = PathFile::lookup(super::exec::copy_string(path)?)?;
            let file = alloc::sync::Arc::try_new(file).map_err(|_| super::errno::ENOMEM as u64)?;
            let hold = at.virtual_mount.and_then(|mount| registry::hold(mount, false).ok());
            crate::ipc::fd::FileDescriptor::try_opened(FdKind::Ipc(file), flags)?.on_mount(hold)
        }
        None => {
            let (fs, node) = names::target(at)?;
            prepare_open_descriptor(OpenFile::new(fs, node), None, at.mount().map(|mount| mount.0), flags, None)?
        }
    };
    installed(sys_open_install(None, entry, &mut Acted::new(notify::ANY)))
}

/// A descriptor for O_PATH of what the mount `on` shows.
pub(super) fn open_mount(on: crate::fs::vfs::mount_table::MountPin, cloexec: u32) -> Result<u64, u64> {
    use super::errno::{EINVAL, ENOENT, ENOMEM};
    use crate::fs::vfs::{file::OpenFile, mount as registry, NodeKind};
    let (id, flags) = (on.id(), O_PATH | cloexec);
    let hold = MountHold::reading(on);
    let of = |file: PathFile| {
        let file = alloc::sync::Arc::try_new(file).map_err(|_| ENOMEM as u64)?;
        crate::ipc::fd::FileDescriptor::try_opened(FdKind::Ipc(file), flags)
    };
    let entry = if let Some(object) = registry::object(id) {
        let file = object.as_any().downcast_ref::<NamespaceFile>().ok_or(EINVAL as u64)?;
        let file = NamespaceFile::opened(file.0.clone(), O_RDONLY)?.on_mount(Some(hold));
        held_open::path_only(file, flags)?
    } else if let Some(top) = registry::virtual_top(id) {
        of(PathFile::lookup(super::exec::copy_string(top)?)?)?.on_mount(Some(hold))
    } else {
        let fs = registry::filesystem(id)?;
        let node = fs.open(registry::root_inode(id).ok_or(ENOENT as u64)?)?;
        let kind = node.filesystem.getattr(node.ino)?.kind;
        if kind == NodeKind::Directory {
            prepare_open_descriptor(OpenFile::new(node.filesystem.clone(), node), None, Some(id), flags, None)?
        } else {
            let name = match registry::one_file(id).filter(|_| kind == NodeKind::Regular) {
                Some(file) => {
                    let (parent, name) = file.place()?;
                    Some(HeldName::new(id, node.mount, node.ino, parent, &name)?)
                }
                None => None,
            };
            let file = PathFile { kind: 0, path: String::new(), node: virtual_node::SyntheticNode::Named, name };
            of(file)?.with_inode(Some((Some(node), hold)))
        }
    };
    installed(sys_open_install(None, entry, &mut Acted::new(notify::ANY)))
}

fn installed(result: SyscallResult) -> Result<u64, u64> {
    match result {
        SyscallResult::Ok(fd) => Ok(fd),
        SyscallResult::Err(errno) => Err(errno),
    }
}

fn install_path(
    file: PathFile, flags: u32, node: Option<crate::ipc::fd::MountedNode>, through: Option<&MountHold>,
    opened: &mut Acted,
) -> SyscallResult {
    let Ok(file) = alloc::sync::Arc::try_new(file) else {
        return SyscallResult::Err(super::errno::ENOMEM as u64);
    };
    match crate::ipc::fd::FileDescriptor::try_opened(FdKind::Ipc(file), flags) {
        Ok(entry) => sys_open_install(None, entry.with_inode(node).on_mount(through.map(MountHold::same)), opened),
        Err(e) => SyscallResult::Err(e),
    }
}

/// The name in /dev of the character device an O_PATH descriptor made by
/// that name holds, for an open through /proc/<pid>/fd (open(2), O_PATH). A
/// device keeps its name (`virtual_node::SyntheticNode`), so opening the held
/// device is an open of that name, with its permission check and effects.
fn held_device(fd: &crate::ipc::fd::FileDescriptor) -> Option<&str> {
    let FdKind::Ipc(object) = &PathOnly::held(&fd.kind).unwrap_or(fd).kind else { return None };
    let file = object.as_any().downcast_ref::<PathFile>()?;
    if file.kind != S_IFCHR || !matches!(file.node, virtual_node::SyntheticNode::Named) {
        return None;
    }
    file.path.strip_prefix("/dev/")
}

/// A modifying open holds its descriptor slot before entering the filesystem.
// proc_pid_fd(5), open(2). Inspect permission does not grant inode access.
fn reopen_held(
    mut fd: crate::ipc::fd::FileDescriptor,
    flags: u32,
    cred: &FileCredentials,
) -> Result<crate::ipc::fd::FileDescriptor, u64> {
    use super::errno::ENXIO;
    use crate::fs::{devfs::disk_file::DiskFile, vfs::{file::OpenFile, FileSystem}};
    if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
        return Err(17);
    }
    if flags & O_DIRECTORY != 0 && !matches!(fd.kind, FdKind::Directory(_)) {
        return Err(20);
    }
    if let Some(held) = PathOnly::held(&fd.kind) {
        return reopen_held(held.try_snapshot().map_err(|e| e as u64)?, flags, cred);
    }
    // A regular file of a virtual filesystem, as by its name. The others are asked below.
    if flags & (3 | O_TRUNC) != O_RDONLY && fd.mount_flags().read_only && fd.namespace_node.is_none()
        && regular_file(&fd).is_none() && descriptor_stat(StatSource::Snapshot(&fd))?.st_mode & S_IFMT == S_IFREG
    {
        return Err(super::errno::EROFS as u64);
    }
    if let Some((node, name)) = regular_file(&fd) {
        let fs = &node.filesystem;
        let attrs = fs.getattr(node.ino)?;
        check_node_open_access(&**fs, node.ino, attrs.attrs, flags, cred)?;
        crate::fs::attrs::inode_flags::may_open(attrs.flags, flags).map_err(|error| error as u64)?;
        let writes = flags & 3 != O_RDONLY || flags & O_TRUNC != 0;
        let hold = fd.mount().map(|held| crate::fs::vfs::mount::hold_on(held.pin().clone(), writes));
        if writes && (hold.as_ref().is_some_and(|held| !held.writes()) || fs.read_only()?) {
            return Err(30);
        }
        let entry = prepare_open_descriptor(
            OpenFile::new(fs.clone(), node.clone()),
            name.cloned(),
            None,
            flags,
            hold,
        )?;
        if flags & O_TRUNC != 0 {
            before_change(fs.as_ref());
            crate::fs::vfs::capability::end(node)?;
            FileSystem::resize(fs.as_ref(), node, 0, cred.clears_set_id(), &|_| Ok(()))?;
            crate::memory::oom::only_once();
            settle_size(fs.as_ref(), node)?;
        }
        return Ok(entry);
    }
    match &fd.kind {
        FdKind::Directory(d) => {
            let (node, mount) = {
                let dir = d.lock();
                (dir.open.node.clone(), dir.namespace_mount)
            };
            if flags & 3 != O_RDONLY {
                return Err(21);
            }
            check_node_open_access(&*node.filesystem, node.ino, node.filesystem.getattr(node.ino)?.attrs, flags, cred)?;
            Ok(prepare_open_descriptor(
                OpenFile::new(node.filesystem.clone(), node),
                None,
                Some(mount),
                flags,
                None,
            )?)
        }
        // The disk is opened again, so a writer makes a claim of its own.
        FdKind::Ipc(object) if object.as_any().is::<DiskFile>() => {
            let disk = object.as_any().downcast_ref::<DiskFile>().ok_or(ENXIO as u64)?;
            if flags & O_PATH != 0 {
                // A handle on the writer itself would keep its claim once it closes.
                fd.kind = FdKind::Ipc(DiskFile::open(disk.device_type(), false, false)?);
                return held_open::path_only(fd, flags);
            }
            check_open_access(crate::fs::devfs::disks::attrs(), flags, cred)?;
            if let Some(node) = &fd.namespace_node {
                check_node_open_access(&*node.filesystem, node.ino, node.filesystem.getattr(node.ino)?.attrs, flags, cred)?;
            }
            let mount = fd.mount().map(|held| held.again());
            let mut entry = disk_descriptor(disk.device_type(), flags)?.on_mount(mount);
            entry.namespace_node = fd.namespace_node.clone();
            Ok(entry)
        }
        // A memory file is opened again, with a position of its own.
        FdKind::Ipc(object) if object.as_any().is::<crate::ipc::shmem::ShmFile>() => {
            let file = object.as_any().downcast_ref::<crate::ipc::shmem::ShmFile>().ok_or(ENXIO as u64)?;
            if flags & O_PATH != 0 {
                // A handle on the writer itself would keep its claim once it closes.
                fd.kind = FdKind::Ipc(file.handle()?);
                return held_open::path_only(fd, flags);
            }
            let mount = fd.mount().map(|held| held.again());
            Ok(file.reopened(flags, cred)?.on_mount(mount))
        }
        // A namespace file is open to any reader and to no writer, root
        // included (observed on Linux 7.0).
        _ if NamespaceFile::of(&fd.kind).is_some() => {
            if flags & O_PATH != 0 {
                return held_open::path_only(fd, flags);
            }
            if flags & (3 | O_TRUNC) != O_RDONLY {
                return Err(super::errno::EPERM as u64);
            }
            crate::ipc::fd::FileDescriptor::try_opened(fd.kind, flags)
        }
        _ => held_open::open(fd, flags, cred, &|device| {
            let tid = crate::task::scheduler::current_thread_id().ok_or(3u64)?; // ESRCH
            let guard = crate::process::manager();
            let (_, process) = guard.as_ref()
                .and_then(|manager| manager.find_process_by_thread(tid)).ok_or(3u64)?;
            Ok(may_read_terminal(device, process))
        }),
    }
}

fn sys_open_install(
    reserved: Option<ReservedSlot>, entry: crate::ipc::fd::FileDescriptor, opened: &mut Acted,
) -> SyscallResult {
    let tid = match &reserved {
        Some(slot) => Some(slot.thread_id),
        None => crate::task::scheduler::current_thread_id(),
    };
    let Some(tid) = tid else {
        return SyscallResult::Err(3);
    };
    let mut reserved = reserved;
    let result = crate::process::with_process_manager(|manager| {
        manager.find_process_by_thread_mut(tid).map(|(_, process)| {
            install_descriptor(&mut process.fd_table, reserved.take(), entry, opened)
        })
    }).flatten();
    match result {
        Some(Ok(fd)) => SyscallResult::Ok(fd as u64),
        Some(Err(errno)) => SyscallResult::Err(errno as u64),
        None => SyscallResult::Err(3),
    }
}

/// sys_lseek - Reposition file offset
///
/// # Arguments
/// * `fd` - File descriptor
/// * `offset` - Offset value
/// * `whence` - SEEK_SET, SEEK_CUR, SEEK_END, SEEK_DATA, or SEEK_HOLE
///
/// On a directory, the position is the getdents64 cookie: SEEK_SET and
/// SEEK_CUR move it, SEEK_END is EINVAL.
///
/// # Returns
/// New file position on success, negative errno on failure
pub fn sys_lseek(fd: i32, offset: i64, whence: i32) -> SyscallResult {
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(3); // ESRCH
    };
    let manager_guard = crate::process::manager();
    let Some((_, process)) = manager_guard
        .as_ref()
        .and_then(|manager| manager.find_process_by_thread(thread_id))
    else {
        return SyscallResult::Err(3); // ESRCH
    };
    let Some(entry) = process.fd_table.get(fd) else {
        return SyscallResult::Err(9); // EBADF
    };

    if entry.status_flags() & O_PATH != 0 {
        return SyscallResult::Err(super::errno::EBADF as u64);
    }
    match &entry.kind {
        FdKind::Device(crate::fs::devfs::DeviceType::Kmsg) => {
            let description = entry.open_description();
            drop(manager_guard);
            match crate::fs::devfs::kmsg::seek(&description.stream_cursor, offset, whence) {
                Ok(pos) => SyscallResult::Ok(pos),
                Err(error) => SyscallResult::Err(error as u64),
            }
        }
        FdKind::Device(device) => match device.seek(whence) {
            Ok(position) => SyscallResult::Ok(position),
            Err(error) => SyscallResult::Err(error as u64),
        },
        FdKind::Ipc(file) => {
            let file = file.clone();
            drop(manager_guard);
            match file.seek(offset, whence) {
                Ok(position) => SyscallResult::Ok(position),
                Err(error) => SyscallResult::Err(error),
            }
        }
        FdKind::RegularFile(file) => {
            if !matches!(whence, SEEK_SET | SEEK_CUR | SEEK_END | SEEK_DATA | SEEK_HOLE) {
                return SyscallResult::Err(22); // EINVAL
            }
            // Keep the original open description even if fd is closed or
            // reused while SEEK_END waits for I/O.
            let file = file.clone();
            drop(manager_guard);
            let mut position = match file.position.enter() {
                Ok(position) => position,
                Err(error) => return SyscallResult::Err(error),
            };
            let base = match whence {
                SEEK_CUR => *position,
                SEEK_END => match file.open.fs.getattr(file.open.node.ino) {
                    Ok(attrs) => attrs.size,
                    Err(error) => return SyscallResult::Err(error.into()),
                },
                _ => 0, // SEEK_SET
            };
            let new_pos = match base.checked_add_signed(offset) {
                Some(new_pos) if new_pos <= i64::MAX as u64 => new_pos,
                _ => return SyscallResult::Err(22), // EINVAL
            };
            let new_pos = if matches!(whence, SEEK_DATA | SEEK_HOLE) {
                match file.open.fs.seek_region(&file.open.node, new_pos, whence == SEEK_DATA) {
                    Ok(found) => found,
                    Err(error) => return SyscallResult::Err(error.into()),
                }
            } else {
                new_pos
            };
            *position = new_pos;
            SyscallResult::Ok(new_pos)
        }
        FdKind::Directory(dir) => {
            // The position is the getdents64 cookie (see sys_getdents64): a
            // value telldir saved, or 0 to rewind. Any non-negative value is
            // accepted; getdents64 resumes at the first record at or after it.
            let (dir, description) = (dir.clone(), entry.open_description());
            drop(manager_guard);
            let _turn = match description.listing.enter() {
                Ok(turn) => turn,
                Err(error) => return SyscallResult::Err(error),
            };
            let mut dir = dir.lock();
            let new_pos = match whence {
                SEEK_SET => Some(offset),
                SEEK_CUR => (dir.position as i64).checked_add(offset),
                _ => return SyscallResult::Err(22), // EINVAL
            };
            let new_pos = match new_pos {
                Some(position) if position >= 0 => position as u64,
                _ => return SyscallResult::Err(22), // EINVAL
            };
            dir.position = new_pos;
            SyscallResult::Ok(new_pos)
        }
        FdKind::ProcfsFile(file) => {
            let file = file.clone();
            drop(manager_guard);
            match file.seek(offset, whence) {
                Ok(position) => SyscallResult::Ok(position),
                Err(error) => SyscallResult::Err(error),
            }
        }
        // Their position is the getdents64 cookie, as a stored directory's is.
        FdKind::ProcfsDirectory { .. } | FdKind::DevfsDirectory | FdKind::DevptsDirectory => {
            let description = entry.open_description();
            drop(manager_guard);
            with_cookie(&description, |cookie| {
                match crate::ipc::fd::seek_from(cookie.load(Ordering::Acquire), None, offset, whence) {
                    Ok(to) => {
                        cookie.store(to, Ordering::Release);
                        SyscallResult::Ok(to)
                    }
                    Err(error) => SyscallResult::Err(error),
                }
            })
        }
        _ => SyscallResult::Err(29), // ESPIPE - not seekable
    }
}

/// sys_fstat - Get file status
///
/// # Arguments
/// * `fd` - File descriptor
/// * `statbuf` - Pointer to stat structure (userspace)
///
/// # Returns
/// 0 on success, negative errno on failure
pub fn sys_fstat(fd: i32, statbuf: u64) -> SyscallResult {
    fstat_into(fd, StatOutput::Native(statbuf))
}

fn fstat_into(fd: i32, out: StatOutput) -> SyscallResult {
    use super::errno::EFAULT;
    if out.address() == 0 {
        return SyscallResult::Err(EFAULT as u64);
    }

    match descriptor_stat(StatSource::Number(fd)) {
        Ok(stat) => out.write(&stat, &crate::process::namespaces::user_ns()),
        Err(errno) => SyscallResult::Err(errno),
    }
}

enum StatSource<'a> {
    Number(i32),
    Snapshot(&'a crate::ipc::fd::FileDescriptor),
}

fn descriptor_stat(source: StatSource<'_>) -> Result<Stat, u64> {
    use super::errno::EBADF;
    // Describe what kind of fstat this is, extracting only the data we need
    // under the PM lock. Release PM before filesystem I/O so IRQ-driven disk
    // completions can run.
    enum FstatKind {
        Pipe(alloc::sync::Arc<spin::Mutex<crate::ipc::pipe::PipeBuffer>>),
        Socket(u64),
        File {
            open: crate::fs::vfs::file::OpenFile,
            mount_id: usize,
        },
        Device {
            device: crate::fs::devfs::DeviceType,
            rdev: u64,
        },
        DevfsDirectory,
        DevptsDirectory,
        PtySlave(alloc::sync::Arc<crate::tty::pty::PtyPair>),
        Fifo(alloc::sync::Arc<spin::Mutex<crate::ipc::fifo::FifoEntry>>),
        ProcfsFile {
            dev: u64,
            inode: u64,
            mode: u32,
            size: i64,
            owner: (Kuid, Kgid),
        },
        ProcfsDirectory {
            dev: u64,
            inode: u64,
            mode: u32,
            owner: (Kuid, Kgid),
        },
        Epoll,
        Ipc(alloc::sync::Arc<dyn crate::ipc::object::IpcFile>),
        Native(crate::ipc::fd::FileDescriptor),
    }

    let describe = |fd_entry: &crate::ipc::fd::FileDescriptor| -> Result<FstatKind, u64> {
        let fd_entry = PathOnly::held(&fd_entry.kind).unwrap_or(fd_entry);
        Ok(if fd_entry.namespace_node.is_some() {
            match fd_entry.try_snapshot() {
                Ok(entry) => FstatKind::Native(entry),
                Err(error) => return Err(error as u64),
            }
        } else {
            match &fd_entry.kind {
                FdKind::Ipc(object) => FstatKind::Ipc(object.clone()),
                // The three descriptors that init starts with are one open console.
                FdKind::StdIo(_) => FstatKind::Device {
                    device: crate::fs::devfs::DeviceType::Console,
                    rdev: make_dev(5, 1),
                },
                FdKind::PipeRead(pipe) | FdKind::PipeWrite(pipe) => FstatKind::Pipe(pipe.clone()),
                FdKind::Socket(socket) => FstatKind::Socket(socket.common.ino()),
                FdKind::RegularFile(file) => FstatKind::File {
                    open: crate::fs::vfs::file::OpenFile::new(file.open.fs.clone(), file.open.node.clone()),
                    mount_id: file.mount_id,
                },
                FdKind::Directory(dir) => {
                    let dir_guard = dir.lock();
                    FstatKind::File {
                        open: crate::fs::vfs::file::OpenFile::new(
                            dir_guard.open.fs.clone(),
                            dir_guard.open.node.clone(),
                        ),
                        mount_id: dir_guard.open.node.mount,
                    }
                }
                FdKind::Device(device_type) => {
                    use crate::fs::devfs;
                    let device_node = devfs::lookup_by_inode(device_type.inode());
                    FstatKind::Device {
                        device: *device_type,
                        rdev: device_node.map(|d| d.rdev()).unwrap_or(0),
                    }
                }
                FdKind::DevfsDirectory => FstatKind::DevfsDirectory,
                FdKind::DevptsDirectory => FstatKind::DevptsDirectory,
                // A master is an open of /dev/ptmx (Linux reports the
                // ptmx node), a slave its /dev/pts entry.
                FdKind::PtyMaster(_) => {
                    let ptmx = crate::fs::devfs::DeviceType::Ptmx;
                    FstatKind::Device {
                        device: ptmx,
                        rdev: crate::fs::devfs::lookup_by_inode(ptmx.inode())
                            .map(|d| d.rdev())
                            .unwrap_or(0),
                    }
                }
                FdKind::PtySlave(pair) => FstatKind::PtySlave(pair.clone()),
                FdKind::FifoRead(_, _, entry)
                | FdKind::FifoWrite(_, _, entry)
                | FdKind::FifoReadWrite(_, _, entry) => FstatKind::Fifo(entry.clone()),
                FdKind::ProcfsFile(file) => FstatKind::ProcfsFile {
                    dev: if matches!(file.source, crate::fs::procfs::ProcEntryType::Sysfs(_)) {
                        crate::fs::procfs::sysfs::DEVICE
                    } else {
                        crate::fs::vfs::mount::PROCFS_DEVICE
                    },
                    inode: file.inode,
                    mode: file.mode,
                    size: file.source.size().unwrap_or(0) as i64,
                    owner: file.owner,
                },
                FdKind::ProcfsDirectory { inode, owner, ref path, .. } => FstatKind::ProcfsDirectory {
                    // By the name alone: this holds the process manager,
                    // and a lookup of a disk goes on to the disk table.
                    dev: if crate::fs::procfs::sysfs::contains(path) {
                        crate::fs::procfs::sysfs::DEVICE
                    } else {
                        crate::fs::vfs::mount::PROCFS_DEVICE
                    },
                    mode: if path.starts_with("/sys/") { 0o755 } else { 0o555 },
                    inode: *inode,
                    owner: *owner,
                },
                FdKind::Epoll(_) => FstatKind::Epoll,
            }
        })
    };
    let kind = match source {
        StatSource::Snapshot(entry) => describe(entry)?,
        StatSource::Number(fd) => {
            let tid = crate::task::scheduler::current_thread_id().ok_or(3u64)?;
            let guard = crate::process::manager();
            let (_, process) = guard.as_ref()
                .and_then(|manager| manager.find_process_by_thread(tid)).ok_or(3u64)?;
            describe(process.fd_table.get(fd).ok_or(EBADF as u64)?)?
        }
    };

    // Build file and directory attributes through the backend after releasing
    // the PM lock and restoring IRQs.
    let mut stat = stat_since_boot();

    match kind {
        FstatKind::Ipc(object) => {
            if let Some(file) = object.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>() {
                fill_user_stat(file.mount, file.attr()?, &mut stat)?;
            } else if let Some(file) = object.as_any().downcast_ref::<PathFile>() {
                stat = match file.current_stat() {
                    Ok(st) => st,
                    Err(e) => return Err(e),
                };
            } else { object.fill_stat(&mut stat); }
        },
        FstatKind::Native(entry) => {
            let Some(handle) = entry.namespace_node else { return Err(EBADF as u64); };
            if let Err(e) = fill_handle_stat(&mut stat, &handle) {
                return Err(e);
            }
        }
        FstatKind::Pipe(pipe) => {
            stat.st_dev = 0xffff0001; // anonymous pipefs, separate from ext2 mounts
            let pipe = pipe.lock();
            stat.st_ino = pipe.inode();
            (stat.st_uid, stat.st_gid) = pipe.owner;
            stat.st_mode = S_IFIFO | pipe.mode;
            stat.st_nlink = 1;
            stat.st_size = 0;
        }
        FstatKind::Socket(ino) => {
            // One number per socket, the same through every descriptor for it.
            stat.st_dev = 0xffff0005;
            stat.st_ino = ino;
            stat.st_mode = S_IFSOCK | 0o777;
            stat.st_nlink = 1;
        }
        FstatKind::File { open, mount_id } => {
            // Backend I/O happens here with the PM lock released.
            let attrs = match open.fs.getattr(open.node.ino) {
                Ok(attrs) => attrs,
                Err(error) => return Err(error.into()),
            };
            stat.st_dev = crate::fs::vfs::device_number(mount_id, attrs.ino);
            stat.st_ino = attrs.ino;
            stat.st_mode = attrs.attrs.mode;
            stat.st_uid = attrs.attrs.uid;
            stat.st_gid = attrs.attrs.gid;
            stat.st_size = attrs.size as i64;
            stat.st_nlink = attrs.nlink as _;
            stat.st_atime = attrs.times.atime.sec;
            stat.st_atime_nsec = attrs.times.atime.nsec.into();
            stat.st_mtime = attrs.times.mtime.sec;
            stat.st_mtime_nsec = attrs.times.mtime.nsec.into();
            stat.st_ctime = attrs.times.ctime.sec;
            stat.st_ctime_nsec = attrs.times.ctime.nsec.into();
            stat.st_blocks = attrs.blocks as i64;
            stat.st_rdev = attrs.rdev;
        }
        FstatKind::Device { device, rdev } => fill_device_stat(&mut stat, device, rdev),
        FstatKind::DevfsDirectory => {
            stat.st_dev = 0xffff0002;
            stat.st_ino = 1;
            stat.st_mode = S_IFDIR | 0o755;
            stat.st_nlink = 2;
        }
        FstatKind::DevptsDirectory => {
            stat.st_dev = crate::fs::vfs::mount::DEVPTS_DEVICE;
            stat.st_ino = 1;
            stat.st_mode = S_IFDIR | 0o755;
            stat.st_nlink = 2;
        }
        FstatKind::PtySlave(pair) => fill_pty_slave_stat(&mut stat, &pair),
        FstatKind::Fifo(entry) => {
            if let Err(e) = fill_fifo_stat(&mut stat, &entry) {
                return Err(e);
            }
        }
        FstatKind::ProcfsFile { dev, inode, size, owner, mode } => {
            stat.st_dev = dev;
            stat.st_ino = inode;
            stat.st_mode = S_IFREG | mode;
            stat.st_nlink = 1;
            stat.st_size = size;
            (stat.st_uid, stat.st_gid) = owner;
        }
        FstatKind::ProcfsDirectory { dev, inode, mode, owner } => {
            stat.st_dev = dev;
            stat.st_ino = inode;
            stat.st_mode = S_IFDIR | mode;
            stat.st_nlink = 2;
            stat.st_size = 0;
            (stat.st_uid, stat.st_gid) = owner;
        }
        FstatKind::Epoll => {
            stat.st_dev = 0xffff0006;
            stat.st_ino = 0;
            stat.st_mode = S_IFREG | 0o600;
            stat.st_nlink = 1;
        }
    }

    Ok(stat)
}

/// A FIFO descriptor keeps the inode open, even after its name is removed.
fn fill_fifo_stat(
    stat: &mut Stat,
    entry: &alloc::sync::Arc<spin::Mutex<crate::ipc::fifo::FifoEntry>>,
) -> Result<(), u64> {
    let handle = crate::arch_without_interrupts(|| entry.lock().handle.clone()).ok_or(5u64)?;
    fill_handle_stat(stat, &handle)
}
fn fill_handle_stat(
    stat: &mut Stat,
    handle: &crate::fs::vfs::VNode,
) -> Result<(), u64> {
    let attrs = handle.filesystem.getattr(handle.ino)?;
    fill_node_stat(stat, &attrs, handle.mount, (attrs.attrs.uid, attrs.attrs.gid));
    Ok(())
}

#[inline(always)]
fn fill_node_stat<U, G>(stat: &mut Stat<U, G>, attrs: &crate::fs::vfs::NodeAttrs, mount: usize, owner: (U, G)) {
    stat.st_dev = crate::fs::vfs::device_number(mount, attrs.ino);
    stat.st_ino = attrs.ino;
    stat.st_mode = attrs.attrs.mode;
    (stat.st_uid, stat.st_gid) = owner;
    stat.st_nlink = attrs.nlink as _;
    stat.st_size = attrs.size as i64;
    stat.st_atime = attrs.times.atime.sec;
    stat.st_atime_nsec = attrs.times.atime.nsec.into();
    stat.st_mtime = attrs.times.mtime.sec;
    stat.st_mtime_nsec = attrs.times.mtime.nsec.into();
    stat.st_ctime = attrs.times.ctime.sec;
    stat.st_ctime_nsec = attrs.times.ctime.nsec.into();
    stat.st_blocks = attrs.blocks as i64;
    stat.st_rdev = attrs.rdev;
}

pub(crate) fn touch_fifo(
    entry: &alloc::sync::Arc<spin::Mutex<crate::ipc::fifo::FifoEntry>>,
    read: bool,
) {
    let event = if read { IN_ACCESS } else { IN_MODIFY };
    let watched = crate::arch_without_interrupts(|| {
        let entry = entry.lock();
        let handle = entry.handle.as_ref()?;
        handle.filesystem.touch(handle, read);
        notify::wanted(event).then(|| handle.clone())
    });
    if let Some(node) = watched {
        notify::piped(&node, event);
    }
}

/// Helper to create device ID from major/minor numbers
fn make_dev(major: u64, minor: u64) -> u64 {
    (major << 8) | (minor & 0xff)
}

/// Convert the VFS node kind to the directory record's ABI type.
fn node_kind_to_dt(kind: crate::fs::vfs::NodeKind) -> u8 {
    use crate::fs::vfs::NodeKind;
    match kind {
        NodeKind::Regular => DT_REG,
        NodeKind::Directory => DT_DIR,
        NodeKind::CharDevice => DT_CHR,
        NodeKind::BlockDevice => DT_BLK,
        NodeKind::Fifo => DT_FIFO,
        NodeKind::Socket => DT_SOCK,
        NodeKind::Symlink => DT_LNK,
    }
}

fn push_dirent64(records: &mut alloc::vec::Vec<u8>, ino: u64, next: i64, d_type: u8, name: &[u8]) -> Result<(), crate::fs::errno::Errno> {
    super::staging::append_dirent64(records, ino, next, d_type, name, 0)
        .map_err(|_| crate::fs::errno::Errno(super::errno::ENOMEM))
}

/// Copy the records `push_dirent64` built to the user buffer at `dirp`.
fn copy_dirents_to_user(dirp: u64, records: &[u8]) -> Result<(), u64> {
    super::userptr::write_user_bytes(dirp, records.as_ptr(), records.len())
}

/// sys_getdents64 - Get directory entries
///
/// Reads directory entries into a buffer in Linux dirent64 format.
///
/// # Arguments
/// * `fd` - File descriptor for an open directory
/// * `dirp` - Pointer to user buffer for directory entries
/// * `count` - Size of the buffer in bytes
///
/// # Returns
/// * On success: Number of bytes written to the buffer
/// * On success with no more entries: 0
/// * On error: Negative errno
pub fn sys_getdents64(fd: i32, dirp: u64, count: u64) -> SyscallResult {
    let mut listed = Acted::new(IN_ACCESS);
    let result = list_directory(fd, dirp, count, &mut listed);
    // Also at the end of the directory, as on Linux.
    listed.after(result, IN_ACCESS)
}

fn list_directory(fd: i32, dirp: u64, count: u64, listed: &mut Acted) -> SyscallResult {
    use super::errno::{EBADF, EFAULT, EINVAL, ENOTDIR};

    log::debug!(
        "sys_getdents64: fd={}, dirp={:#x}, count={}",
        fd,
        dirp,
        count
    );

    // Validate buffer pointer
    if dirp == 0 {
        return SyscallResult::Err(EFAULT as u64);
    }

    // Validate count
    if count == 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();

    // Get current process and find the fd
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("sys_getdents64: No current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    let mut manager_guard = crate::process::manager();
    let process = match &mut *manager_guard {
        Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
            Some((_, p)) => p,
            None => {
                log::error!("sys_getdents64: Process not found for thread {}", thread_id);
                return SyscallResult::Err(3); // ESRCH
            }
        },
        None => {
            log::error!("sys_getdents64: Process manager not initialized");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    // Get fd entry
    let fd_entry = match process.fd_table.get(fd) {
        Some(entry) => entry,
        None => return SyscallResult::Err(EBADF as u64),
    };

    if fd_entry.status_flags() & O_PATH != 0 {
        return SyscallResult::Err(EBADF as u64);
    }
    listed.on(fd_entry);
    if let FdKind::Ipc(object) = &fd_entry.kind {
        let object = object.clone();
        drop(manager_guard);
        return match object.getdents(dirp, count as usize) {
            Ok(n) => SyscallResult::Ok(n),
            Err(e) => SyscallResult::Err(e),
        };
    }

    // Handle DevfsDirectory specially
    if let FdKind::DevfsDirectory = &fd_entry.kind {
        let description = fd_entry.open_description();
        drop(manager_guard);
        return with_cookie(&description, |cookie| handle_devfs_getdents64(cookie, dirp, count as usize));
    }

    // Handle DevptsDirectory specially
    if let FdKind::DevptsDirectory = &fd_entry.kind {
        let description = fd_entry.open_description();
        drop(manager_guard);
        return with_cookie(&description, |cookie| handle_devpts_getdents64(cookie, dirp, count as usize));
    }

    // Handle ProcfsDirectory specially
    if matches!(fd_entry.kind, FdKind::ProcfsDirectory { .. }) {
        let path = match fd_entry.kind.try_snapshot() {
            Ok(FdKind::ProcfsDirectory { path, .. }) => path,
            Ok(_) => unreachable!("snapshot preserves the descriptor kind"),
            Err(errno) => return SyscallResult::Err(errno as u64),
        };
        let description = fd_entry.open_description();
        let mount = fd_entry.mount().map(MountHold::id);
        drop(manager_guard);
        let pids = match crate::fs::procfs::pids_of(mount) {
            Ok(pids) => pids,
            Err(errno) => return SyscallResult::Err(errno),
        };
        return with_cookie(&description, |cookie| handle_procfs_getdents64(cookie, dirp, count as usize, &path, &pids));
    }

    // Must be a directory fd
    let dir_file = match &fd_entry.kind {
        FdKind::Directory(dir) => dir.clone(),
        _ => return SyscallResult::Err(ENOTDIR as u64),
    };
    let atime = fd_entry.updates_atime();
    let description = fd_entry.open_description();
    drop(manager_guard);
    let _turn = match description.listing.enter() {
        Ok(turn) => turn,
        Err(error) => return SyscallResult::Err(error),
    };

    let (open, start_position, ended) = {
        let dir = dir_file.lock();
        (
            crate::fs::vfs::file::OpenFile::new(dir.open.fs.clone(), dir.open.node.clone()),
            dir.position,
            dir.ended,
        )
    };
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_DENTS_FD);

    let mut records = alloc::vec::Vec::new();
    let buffer_size = count as usize;
    let mut new_position = start_position;
    let mut now_ended = None;
    let traversal = open.dirent_names(start_position, ended, &mut |entry, next_cookie| {
        let reclen = super::staging::dirent64_len(entry.name.len());
        if reclen > buffer_size - records.len() {
            return if records.is_empty() {
                Err(crate::fs::errno::Errno(EINVAL))
            } else {
                Ok(false)
            };
        }
        super::staging::append_dirent64(
            &mut records,
            entry.ino,
            next_cookie as i64,
            node_kind_to_dt(entry.kind),
            entry.name,
            buffer_size,
        )
        .map_err(|_| crate::fs::errno::Errno(super::errno::ENOMEM))?;
        new_position = next_cookie;
        Ok(true)
    });
    match traversal {
        Ok(listed) => (new_position, now_ended) = (listed.next, listed.end),
        Err(errno) if errno.0 == super::errno::ENOMEM => return SyscallResult::Err(errno.into()),
        // Once records are available, return those bytes and resume after them.
        Err(_) if !records.is_empty() => {},
        Err(errno) => return SyscallResult::Err(errno.into()),
    }
    if atime {
        open.listed();
    }
    let bytes_written = records.len();
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_DENTS_BACKEND);

    if let Err(errno) = copy_dirents_to_user(dirp, &records) {
        return SyscallResult::Err(errno);
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_DENTS_COPY);

    {
        let mut dir = dir_file.lock();
        crate::memory::oom::note_changed();
        (dir.position, dir.ended) = (new_position, now_ended);
    }
    drop(records);
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_DENTS_POSITION);

    log::debug!(
        "sys_getdents64: wrote {} bytes, new_position={}",
        bytes_written,
        new_position
    );
    SyscallResult::Ok(bytes_written as u64)
}

/// sys_unlink - Delete a file
///
/// Removes a directory entry for the specified pathname. If this is the
/// last link to the file and no processes have it open, the file is deleted.
///
/// # Arguments
/// * `pathname` - Path to the file (userspace pointer to null-terminated string)
///
/// # Returns
/// 0 on success, negative errno on failure
///
/// # Errors
/// * ENOENT - File does not exist
/// * EISDIR - pathname refers to a directory
/// * EACCES - Permission denied
/// * EIO - I/O error
pub fn sys_unlink(pathname: u64) -> SyscallResult {
    sys_unlink_from(AT_FDCWD, pathname)
}
fn sys_unlink_from(dirfd: i32, pathname: u64) -> SyscallResult {
    use super::errno::{EISDIR, ENOENT, EPERM};
    use crate::fs::{errno::Errno, namei::{self, FinalPart, Target}};

    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();
    let raw = match super::userptr::copy_path_bytes_from_user(pathname) {
        Ok(path) => path,
        Err(errno) => return SyscallResult::Err(errno),
    };
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_UNL_COPY_IN);
    let start = match super::at_path::directory_start(dirfd, raw.starts_with(b"/"), super::metadata::directory) {
        Ok(start) => start,
        Err(errno) => return SyscallResult::Err(errno),
    };
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_UNL_DIRFD);
    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_UNL_CREDS);
    let walked = namei::unlink_from(&raw, start, &cred, &|parent, name| {
        // What inotify(7) tells of the file needs the full walk.
        if notify::wanted(notify::ANY) {
            return None;
        }
        before_change(&*parent.filesystem);
        crate::fs::vfs::acl::with_acls(&*parent.filesystem, &cred, |acls| {
            parent.filesystem.unlink_file(parent.ino, name, &|attrs, victim| {
                super::fifo_policy::check_parent_edit(&attrs, &cred, Some(victim), acls.of(&attrs)?)
                    .map(|_| ())
                    .map_err(|errno| Errno(errno as i32))
            }).transpose()
        }).transpose().map(|done| done.and_then(|()| settle_names(parent, None)))
    });
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_UNL_WALK);
    let resolved = match walked {
        Ok(Some(resolved)) => resolved,
        Ok(None) => {
            drop(raw);
            drop(cred);
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::WORK_UNL_TAIL);
            return SyscallResult::Ok(0);
        }
        Err(errno) => return SyscallResult::Err(errno),
    };
    let path = resolved.virtual_path().unwrap_or("");

    log::debug!("sys_unlink: path={}", path);

    // Memory files and queues, and the files that a program serves.
    if matches!(resolved.target, Target::Virtual | Target::User { .. }) {
        crate::memory::oom::only_once();
    }
    if resolved.target == Target::Virtual && !resolved.is_absent() && resolved.entered.is_none() {
        if let Err(errno) = resolved.may_change() {
            return SyscallResult::Err(errno);
        }
    }
    if let Some(result) = crate::ipc::shmem::unlink_path(path) {
        return result;
    }
    if let Some(result) = crate::ipc::mqueue::dev::unlink_path(path) {
        if notify::wanted(notify::ANY) && matches!(result, SyscallResult::Ok(_)) {
            notify::generated_gone(path);
        }
        return result;
    }

    if resolved.final_part != FinalPart::Name {
        return SyscallResult::Err(EISDIR as u64);
    }
    match resolved.target {
        Target::User { mount, node, parent } => {
            let result = ufs_status(crate::fs::ufs::path::remove(mount, node, parent, resolved.final_name(), false, &cred));
            return tell_user_removed(result, (mount, node, parent), resolved.final_name(), false);
        }
        Target::Absent { .. } => return SyscallResult::Err(ENOENT as u64),
        // unlink(2): the name is a mount point.
        Target::Virtual if resolved.entered.is_some() => return SyscallResult::Err(super::errno::EBUSY as u64),
        Target::Virtual => return SyscallResult::Err(EPERM as u64),
        Target::Inode { .. } if resolved.is_mount_point() => return SyscallResult::Err(super::errno::EBUSY as u64),
        Target::Inode { mount, .. } => {
            if let Err(errno) = crate::fs::vfs::mount::may_write(mount.0) { return SyscallResult::Err(errno.into()); }
        }
    }

    let unlink_result = remove_entry(&resolved, false, &cred);

    match unlink_result {
        Ok(()) => {
            log::debug!("sys_unlink: successfully unlinked {}", path);
            SyscallResult::Ok(0)
        }
        Err(e) => {
            log::debug!("sys_unlink: failed: {:?}", e);
            SyscallResult::Err(e.into())
        }
    }
}

/// inotify(7): `name`, of (its mount, its node, its directory), was removed from a
/// filesystem that a program serves.
fn tell_user_removed(
    result: SyscallResult, (mount, node, parent): (u64, u64, Option<u64>), name: &[u8], directory: bool,
) -> SyscallResult {
    if notify::wanted(notify::ANY) && matches!(result, SyscallResult::Ok(_)) {
        notify::user_gone(mount, node);
        if let Some(parent) = parent {
            notify::user_entry(mount, parent, name, directory, IN_DELETE);
        }
    }
    result
}

/// Check the current entry, then let the backend validate the policy snapshot
/// while holding mutation exclusion. A competing rename/chown/chmod retries
/// the VFS policy; it cannot authorize removal of a different owner's entry.
fn remove_entry(
    resolved: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>,
    directory: bool,
    cred: &FileCredentials,
) -> Result<(), crate::fs::errno::Errno> {
    use crate::fs::{errno::Errno, vfs::{names, path_cache, Remove}};
    // Bound namespace contention so the syscall returns to signal delivery.
    let mut walked = resolved.terminal_attrs.map(|(_, attrs)| attrs);
    for _ in 0..16 {
        let (fs, parent, attrs) = names::entry_dir(resolved)?;
        let victim = match walked.take() {
            Some(victim) => victim,
            None => path_cache::lookup_attrs(&parent, resolved.final_name())?
                .ok_or(Errno(super::errno::ENOENT))?,
        };
        let acl = crate::fs::vfs::acl::access(&*fs, parent.ino, attrs.attrs, cred);
        super::fifo_policy::check_parent_edit(&attrs, cred, Some(victim.attrs), acl.as_ref())
            .map_err(|errno| Errno(errno as i32))?;
        crate::fs::attrs::inode_flags::may_change(victim.flags).map_err(Errno)?;
        before_change(&*fs);
        let remove = || fs.remove(parent.ino, resolved.final_name(), Remove {
            directory,
            expected: victim.ino,
            owner: victim.attrs.uid,
            parent: attrs.attrs,
        });
        let watched = notify::wanted(notify::ANY).then(|| notify::Victim::hold(&parent, victim.ino)).flatten();
        // Each attempt claims the directory it is about to remove.
        let removed = if directory {
            crate::fs::vfs::mount::removing(parent.mount, victim.ino, remove)
        } else {
            remove()
        };
        match removed.and_then(|()| settle_names(&parent, None)) {
            Err(Errno(super::errno::EAGAIN)) => continue,
            Ok(()) if directory || notify::wanted(notify::ANY) => {
                if directory {
                    held_names::folder_removed(parent.mount, victim.ino, parent.ino, resolved.final_name());
                }
                if !notify::wanted(notify::ANY) {
                    return Ok(());
                }
                held_names::removed(parent.mount, victim.ino, parent.ino, resolved.final_name());
                if let Some(watched) = watched {
                    watched.lost_name(directory);
                }
                notify::entry(parent.mount, parent.ino, resolved.final_name(), directory, IN_DELETE);
                return Ok(());
            }
            result => return result,
        }
    }
    Err(Errno(super::errno::EAGAIN))
}

/// sys_rename - Rename/move a file or directory
///
/// Renames oldpath to newpath as one transaction: newpath names either what
/// it named before or the renamed entry at every instant, and a failure
/// leaves the tree as it was. An existing newpath is replaced when it is a
/// non-directory and oldpath is too, or an empty directory and oldpath is a
/// directory. Neither final symlink is followed.
///
/// # Arguments
/// * `oldpath` - Current path (userspace pointer to null-terminated string)
/// * `newpath` - New path (userspace pointer to null-terminated string)
///
/// # Returns
/// 0 on success, negative errno on failure. When both names are links to the
/// same file, rename succeeds and changes nothing.
///
/// # Errors
/// * ENOENT - oldpath does not exist
/// * EISDIR - newpath is a directory but oldpath is not
/// * ENOTDIR - oldpath is a directory but newpath is not, or a pathname
///   ending in `/` names a non-directory
/// * ENOTEMPTY - newpath is a non-empty directory
/// * EINVAL - a final component is `.` or `..`, or a directory would move
///   into itself or a descendant
/// * EBUSY - an operand is a filesystem root, or newpath is a directory in use
/// * EXDEV - the names are on different filesystems
/// * ENOSPC - newpath's directory has no room for the name
/// * EMLINK - a directory would move into a directory with the most links
///   ext2 allows
/// * EIO - I/O error
pub fn sys_rename(oldpath: u64, newpath: u64) -> SyscallResult {
    sys_rename_from(AT_FDCWD, oldpath, AT_FDCWD, newpath, RenameMode::Replace)
}
fn sys_rename_from(olddirfd: i32, oldpath: u64, newdirfd: i32, newpath: u64, mode: RenameMode) -> SyscallResult {
    use super::errno::{EBUSY, EINVAL, ENOENT, EXDEV};
    use crate::fs::{errno::Errno, namei::{FinalPart, Target}, vfs::{names, NodeKind}};

    // rename acts on the names themselves: neither final symlink is followed.
    let old = match resolve_user_rename_at(olddirfd, oldpath) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let new = match resolve_user_rename_at(newdirfd, newpath) {
        Ok(r) => r,
        Err(e) => return e,
    };

    let exchange = mode == RenameMode::Exchange;
    // Shared memory objects have no exchange (renameat2(2): EINVAL for a
    // flag the filesystem does not support).
    let shm = |name: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>| crate::ipc::shmem::is_shm_path(name.virtual_path().unwrap_or(""));
    if exchange && (shm(&old) || shm(&new)) {
        return SyscallResult::Err(EINVAL as u64);
    }
    if shm(&old) && shm(&new) {
        if let Err(errno) = old.may_change().and_then(|()| new.may_change()) {
            return SyscallResult::Err(errno);
        }
    }
    if let Some(result) = crate::ipc::shmem::rename_path(
        old.virtual_path().unwrap_or(""),
        new.virtual_path().unwrap_or(""),
        mode == RenameMode::NoReplace,
    ) {
        return result;
    }
    log::debug!("sys_rename: old={}, new={}", String::from_utf8_lossy(&old.name), String::from_utf8_lossy(&new.name));

    for operand in [&old, &new] {
        match operand.final_part {
            FinalPart::SelfDir | FinalPart::ParentDir => return SyscallResult::Err(EINVAL as u64),
            FinalPart::RootDir => return SyscallResult::Err(EBUSY as u64),
            FinalPart::Name => {}
        }
    }
    if old.is_mount_point() || new.is_mount_point() { return SyscallResult::Err(EBUSY as u64); }
    match (old.target, new.target) {
        (Target::User { mount, node, parent }, Target::User { mount: dest_mount, parent: dest_parent, .. }) => {
            if node == 0 { return SyscallResult::Err(ENOENT as u64); }
            if mount != dest_mount { return SyscallResult::Err(EXDEV as u64); }
            // The userspace filesystem protocol has no exchange.
            if exchange { return SyscallResult::Err(EINVAL as u64); }
            let (Some(parent), Some(dest_parent)) = (parent, dest_parent) else { return SyscallResult::Err(EBUSY as u64); };
            let cred = match current_file_credentials() { Ok(c) => c, Err(e) => return SyscallResult::Err(e) };
            let result = ufs_status(crate::fs::namei::renaming_served(|| crate::fs::ufs::path::rename(mount, node, parent, old.final_name(),
                dest_parent, new.final_name(), mode == RenameMode::Replace, old.trailing_slash || new.trailing_slash, &cred), || true));
            if notify::wanted(notify::ANY) && matches!(result, SyscallResult::Ok(_)) {
                let directory = crate::fs::ufs::path::getattr(mount, node).is_ok_and(|attr| crate::fs::ufs::path::attrs(attr).is_dir());
                let over = match new.target {
                    Target::User { node: over, .. } if over != 0 && over != node => Some(over),
                    _ => None,
                };
                notify::renamed(&notify::Side(notify::Key::user(mount, parent), old.final_name()),
                    &notify::Side(notify::Key::user(mount, dest_parent), new.final_name()),
                    notify::Key::user(mount, node), directory, || {
                        if let Some(over) = over {
                            notify::user_gone(mount, over);
                        }
                    });
            }
            return result;
        }
        (Target::User { node: 0, .. }, _) => return SyscallResult::Err(ENOENT as u64),
        (Target::User { .. }, _) | (_, Target::User { .. }) => return SyscallResult::Err(EXDEV as u64),
        _ => {}
    }
    let mount = match old.target {
        Target::User { .. } => return SyscallResult::Err(EXDEV as u64),
        Target::Absent { .. } => return SyscallResult::Err(ENOENT as u64),
        Target::Virtual => return SyscallResult::Err(EXDEV as u64),
        Target::Inode { mount, .. } => mount,
    };
    if old.is_mount_point() || new.is_mount_point() {
        return SyscallResult::Err(EBUSY as u64);
    }
    // Both names must be on the same filesystem
    if new.mount() != Some(mount) {
        return SyscallResult::Err(EXDEV as u64);
    }
    if let Err(errno) = crate::fs::vfs::mount::may_write(mount.0) { return SyscallResult::Err(errno.into()); }
    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // The inode the backend moved, unless both names were links to it.
    let moved = core::cell::Cell::new(None);
    // The inode whose name it took.
    let taken = core::cell::Cell::new(None);
    let mut watched = None;
    let result = (|| {
        let (fs, old_dir, _) = names::entry_dir(&old)?;
        let (_, new_dir, _) = names::entry_dir(&new)?;
        if let (true, Target::Inode { ino, .. }) = (notify::wanted(notify::ANY) && !exchange, new.target) {
            watched = notify::Victim::hold(&new_dir, ino);
        }
        let moves = || {
            let moved: Option<((u64, bool), Option<(u64, bool)>)> = moved.get();
            moved.is_some_and(|((_, directory), other)| directory || other.is_some_and(|(_, directory)| directory))
        };
        // Whether a directory can go from one to the other, as the walks found the two.
        let folder = |name: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>| {
            matches!(name.target, Target::Inode { file_type: NodeKind::Directory, .. })
        };
        let crosses = core::cell::Cell::new(old_dir.ino != new_dir.ino && (folder(&old) || exchange && folder(&new)));
        let edit = || crate::fs::vfs::acl::with_acls(&*fs, &cred, |acls| fs.rename(old_dir.ino, old.final_name(), new_dir.ino, new.final_name(), mode,
            &|parent, dest_parent, source, victim| {
                super::fifo_policy::check_parent_edit(&parent, &cred, Some(source.attrs), acls.of(&parent)?)
                    .map_err(|errno| Errno(errno as i32))?;
                let dest_acl = acls.of(&dest_parent)?;
                super::fifo_policy::check_parent_edit(&dest_parent, &cred, victim.map(|v| v.attrs), dest_acl)
                    .map_err(|errno| Errno(errno as i32))?;
                // ioctl_iflags(2): an immutable or append-only file keeps its names.
                let fixed = crate::fs::attrs::inode_flags::may_change;
                fixed(source.flags).map_err(Errno)?;
                victim.map_or(Ok(()), |v| fixed(v.flags)).map_err(Errno)?;
                // A directory that changes parent needs write access to it
                // (its `..`); with an exchange the other operand moves too.
                let moves = |node: &crate::fs::vfs::NodeAttrs| -> Result<bool, Errno> {
                    Ok(old_dir.ino != new_dir.ino && node.kind == NodeKind::Directory && !acls.may(node, 2)?)
                };
                if moves(&source)? || (exchange && victim.as_ref().map(moves).transpose()?.unwrap_or(false)) {
                    return Err(Errno(super::errno::EACCES));
                }
                // A trailing slash names a directory: both on the source for a
                // rename, each on its own operand for an exchange.
                let not_dir = |node: &crate::fs::vfs::NodeAttrs| node.kind != NodeKind::Directory;
                let slash = if exchange {
                    (old.trailing_slash && not_dir(&source)) || (new.trailing_slash && victim.as_ref().is_some_and(not_dir))
                } else {
                    (old.trailing_slash || new.trailing_slash) && not_dir(&source)
                };
                if slash {
                    return Err(Errno(super::errno::ENOTDIR));
                }
                // Another entry has taken the name since. `renaming` is told of it first.
                if old_dir.ino != new_dir.ino && !crosses.get() && (!not_dir(&source) || exchange && victim.as_ref().is_some_and(|v| !not_dir(v))) {
                    crosses.set(true);
                    return Err(Errno(super::errno::EAGAIN));
                }
                let same = victim.is_some_and(|v| v.ino == source.ino);
                if let Some(victim) = victim.filter(|_| !same && !exchange) {
                    crate::fs::vfs::swap_files::may_unlink(old_dir.mount, victim.ino)?;
                }
                let other = victim.filter(|_| exchange).map(|v| (v.ino, v.kind == NodeKind::Directory));
                moved.set((!same).then_some(((source.ino, source.kind == NodeKind::Directory), other)));
                taken.set(victim.filter(|_| !exchange).map(|v| (v.ino, v.kind == NodeKind::Directory)));
                Ok(())
            }));
        let known = crosses.get();
        let between = || crosses.get().then(|| [&*old_dir, &*new_dir]);
        match crate::fs::namei::renaming(between(), edit, moves) {
            Err(Errno(super::errno::EAGAIN)) if known != crosses.get() => crate::fs::namei::renaming(between(), edit, moves)?,
            renamed => renamed?,
        }
        settle_names(&old_dir, None)?;
        if new_dir.ino != old_dir.ino {
            settle_names(&new_dir, None)?;
        }
        Ok::<_, Errno>((old_dir, new_dir))
    })();
    match result {
        Ok((old_dir, new_dir)) => {
            let told = notify::wanted(notify::ANY);
            let device = old_dir.mount;
            let sides = [&old_dir, &new_dir].map(|dir| notify::Key::inode(device, dir.ino));
            let from = notify::Side(sides[0], old.final_name());
            let to = notify::Side(sides[1], new.final_name());
            let names = [(old_dir.ino, old.final_name()), (new_dir.ino, new.final_name())];
            let renamed = |(ino, directory): (u64, bool), from, to| {
                if !directory {
                    held_names::renamed(device, ino, from, to);
                }
            };
            match moved.get() {
                Some((source, Some(other))) => {
                    renamed(source, names[0], names[1]);
                    renamed(other, names[1], names[0]);
                    if told {
                        notify::renamed(&from, &to, notify::Key::inode(device, source.0), source.1, || {});
                        notify::renamed(&to, &from, notify::Key::inode(device, other.0), other.1, || {});
                    }
                }
                Some(((ino, directory), None)) => {
                    match taken.get() {
                        Some((victim, true)) => held_names::folder_removed(device, victim, names[1].0, names[1].1),
                        Some((victim, false)) if told => held_names::removed(device, victim, names[1].0, names[1].1),
                        _ => {}
                    }
                    renamed((ino, directory), names[0], names[1]);
                    if told {
                        // The file whose name was taken is let go after the move is told.
                        notify::renamed(&from, &to, notify::Key::inode(device, ino), directory, || {
                            if let (Some(watched), Some((_, directory))) = (&watched, taken.get()) {
                                watched.lost_name(directory);
                            }
                        });
                    }
                }
                None => {}
            }
            SyscallResult::Ok(0)
        }
        Err(errno) => SyscallResult::Err(errno.into()),
    }
}

/// sys_rmdir - Remove an empty directory
///
/// Removes the directory specified by pathname if it is empty
/// (contains only "." and ".." entries).
///
/// # Arguments
/// * `pathname` - Path to the directory (userspace pointer to null-terminated string)
///
/// # Returns
/// 0 on success, negative errno on failure
///
/// # Errors
/// * ENOENT - Directory does not exist
/// * ENOTDIR - pathname is not a directory
/// * ENOTEMPTY - Directory is not empty
/// * EBUSY - Directory is a mount point, or a mount shows it (MS_BIND). One
///   that is only open, or a working directory, is removed: its holder keeps
///   an unlinked directory with no entries
/// * EINVAL - pathname is "." or ends with "/."
/// * EIO - I/O error
pub fn sys_rmdir(pathname: u64) -> SyscallResult {
    sys_rmdir_from(AT_FDCWD, pathname)
}
fn sys_rmdir_from(dirfd: i32, pathname: u64) -> SyscallResult {
    use super::errno::{EBUSY, EINVAL, ENOENT, ENOTDIR, ENOTEMPTY};
    use crate::fs::namei::{FinalPart, Target};

    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();
    // rmdir removes the name itself: a final symlink is not followed.
    let resolved = match resolve_user_entry_at(dirfd, pathname) {
        Ok(r) => r,
        Err(e) => return e,
    };
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_RMD_RESOLVE);

    log::debug!("sys_rmdir: path={}", String::from_utf8_lossy(&resolved.name));

    match resolved.final_part {
        FinalPart::SelfDir => return SyscallResult::Err(EINVAL as u64),
        FinalPart::ParentDir => return SyscallResult::Err(ENOTEMPTY as u64),
        FinalPart::RootDir => return SyscallResult::Err(EBUSY as u64),
        FinalPart::Name => {}
    }
    if resolved.is_mount_point() {
        return SyscallResult::Err(EBUSY as u64);
    }
    match resolved.target {
        Target::User { mount, node, parent } => {
            let cred = match current_file_credentials() { Ok(c) => c, Err(e) => return SyscallResult::Err(e) };
            let result = ufs_status(crate::fs::ufs::path::remove(mount, node, parent, resolved.final_name(), true, &cred));
            return tell_user_removed(result, (mount, node, parent), resolved.final_name(), true);
        }
        Target::Absent { .. } => return SyscallResult::Err(ENOENT as u64),
        Target::Virtual => return SyscallResult::Err(ENOTDIR as u64),
        Target::Inode { mount, .. } => {
            if let Err(errno) = crate::fs::vfs::mount::may_write(mount.0) { return SyscallResult::Err(errno.into()); }
        }
    }

    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_RMD_CHECKS);
    let rmdir_result = remove_entry(&resolved, true, &cred);
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    lap.lap(crate::profile::WORK_RMD_REMOVE);

    match rmdir_result {
        Ok(()) => {
            log::debug!(
                "sys_rmdir: successfully removed directory {}",
                String::from_utf8_lossy(&resolved.name)
            );
            drop(resolved);
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            lap.lap(crate::profile::WORK_RMD_TAIL);
            SyscallResult::Ok(0)
        }
        Err(e) => {
            log::debug!("sys_rmdir: failed: {:?}", e);
            SyscallResult::Err(e.into())
        }
    }
}

/// sys_link - Create a hard link to a file
///
/// Creates a new hard link pointing to an existing file. Both paths
/// must be on the same filesystem. Hard links to directories are not allowed.
///
/// # Arguments
/// * `oldpath` - Path to the existing file (userspace pointer to null-terminated string)
/// * `newpath` - Path for the new link (userspace pointer to null-terminated string)
///
/// # Returns
/// 0 on success, negative errno on failure
///
/// # Errors
/// * ENOENT - oldpath does not exist
/// * EEXIST - newpath already exists
/// * EPERM - oldpath is a directory
/// * ENOTDIR - A component in path is not a directory
/// * ENOSPC - No space in target directory
/// * EMLINK - oldpath has the most links ext2 allows
/// * EIO - I/O error
pub fn sys_link(oldpath: u64, newpath: u64) -> SyscallResult {
    sys_link_from(AT_FDCWD, oldpath, AT_FDCWD, newpath)
}
fn sys_link_from(olddirfd: i32, oldpath: u64, newdirfd: i32, newpath: u64) -> SyscallResult {
    use super::errno::{EEXIST, ENOENT, EPERM, EXDEV};
    use crate::fs::{errno::Errno, namei::{FinalPart, Target}, vfs::names};

    let old = match resolve_user_at(olddirfd, oldpath, false) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let new = match resolve_user_create_at(newdirfd, newpath) {
        Ok(r) => r,
        Err(e) => return e,
    };

    if new.target == Target::Virtual && old.target == Target::Virtual {
        if let Err(errno) = new.may_change() {
            return SyscallResult::Err(errno);
        }
    }
    if let Some(result) = crate::ipc::shmem::link_path(old.virtual_path().unwrap_or(""), new.virtual_path().unwrap_or("")) {
        return result;
    }
    log::debug!("sys_link: oldpath={}, newpath={}", String::from_utf8_lossy(&old.name), String::from_utf8_lossy(&new.name));

    let mount = match old.target {
        Target::Absent { .. } | Target::User { node: 0, .. } => return SyscallResult::Err(ENOENT as u64),
        Target::User { mount, .. } => return SyscallResult::Err(match new.target {
            Target::User { mount: dest, .. } if mount == dest => EPERM,
            _ => EXDEV,
        } as u64),
        Target::Virtual => return SyscallResult::Err(EXDEV as u64),
        Target::Inode { mount, .. } => mount,
    };
    if new.mount() != Some(mount) {
        return SyscallResult::Err(EXDEV as u64);
    }
    match new.target {
        Target::Inode { .. } => return SyscallResult::Err(EEXIST as u64),
        _ if new.final_part != FinalPart::Name => return SyscallResult::Err(EEXIST as u64),
        // Only a directory is created at a name ending in `/`.
        Target::Absent { .. } if new.trailing_slash => return SyscallResult::Err(ENOENT as u64),
        Target::Absent { mount: m, .. } if m == mount => {}
        _ => {
            log::error!("sys_link: cross-filesystem link not supported");
            return SyscallResult::Err(EXDEV as u64);
        }
    }
    if let Err(errno) = crate::fs::vfs::mount::may_write(mount.0) { return SyscallResult::Err(errno.into()); }

    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let link_result = (|| {
        let (fs, source) = names::target(&old)?;
        let (_, parent, _) = names::entry_dir(&new)?;
        crate::fs::vfs::acl::with_acls(&*fs, &cred, |acls| fs.link(source.ino, parent.ino, new.final_name(), &|parent, target| {
            super::fifo_policy::check_parent_edit(&parent, &cred, None, acls.of(&parent)?)
                .map_err(|errno| Errno(errno as i32))?;
            if !may_link(&cred, &target, acls)? {
                return Err(Errno(EPERM));
            }
            crate::fs::attrs::inode_flags::may_change(target.flags).map_err(Errno)?;
            Ok(())
        }))?;
        settle_names(&parent, None)
    })();

    match link_result {
        Ok(()) => {
            if notify::wanted(notify::ANY) {
                if let Some(source) = old.handle() {
                    notify::named(source.mount, source.ino, None, IN_ATTRIB);
                }
                tell_created(&new, false);
            }
            log::debug!(
                "sys_link: successfully created hard link {} -> {}",
                String::from_utf8_lossy(&new.name),
                String::from_utf8_lossy(&old.name)
            );
            SyscallResult::Ok(0)
        }
        Err(e) => {
            log::debug!(
                "sys_link: {} -> {} failed: errno={}",
                String::from_utf8_lossy(&new.name),
                String::from_utf8_lossy(&old.name),
                e.0
            );
            SyscallResult::Err(e.into())
        }
    }
}

/// Whether `cred` may make a new name for a file with `target` attributes:
/// its owner, CAP_FOWNER, or a caller who may both read and write it. A user cannot
/// pin another user's file under a name of their own, in `/tmp` or anywhere
/// else, where a later chmod, rename or set-ID update would not reach it.
fn may_link(
    cred: &FileCredentials,
    target: &crate::fs::vfs::NodeAttrs,
    acls: &crate::fs::vfs::acl::Acls<'_>,
) -> Result<bool, crate::fs::errno::Errno> {
    Ok(cred.owns(target.attrs) || acls.may(target, 6)?)
}

/// sys_mkdir - Create a directory
///
/// Creates a new directory with the specified pathname and mode.
///
/// # Arguments
/// * `pathname` - Path for the new directory (userspace pointer to null-terminated string)
/// * `mode` - Directory permission bits (e.g., 0o755)
///
/// # Returns
/// 0 on success, negative errno on failure
///
/// # Errors
/// * ENOENT - Parent directory does not exist
/// * EEXIST - Directory already exists
/// * ENOTDIR - Component in path is not a directory
/// * ENOSPC - No space for new directory
/// * EMLINK - The parent directory has the most links ext2 allows
/// * EIO - I/O error
pub fn sys_mkdir(pathname: u64, mode: u32) -> SyscallResult {
    sys_mkdir_from(AT_FDCWD, pathname, mode)
}
fn sys_mkdir_from(dirfd: i32, pathname: u64, mode: u32) -> SyscallResult {
    use super::errno::{EEXIST, EPERM};
    use crate::fs::{attrs::InodeAttrs, vfs::{names, NewNode}};
    use crate::fs::namei::{FinalPart, Target};

    // A final symlink, even a dangling one, is an existing name.
    let resolved = match resolve_user_create_at(dirfd, pathname) {
        Ok(r) => r,
        Err(e) => return e,
    };
    let path = resolved.virtual_path().unwrap_or("");

    log::debug!("sys_mkdir: path={}, mode={:#o}", path, mode);

    if resolved.final_part != FinalPart::Name {
        return SyscallResult::Err(EEXIST as u64);
    }
    match resolved.target {
        Target::User { mount, node, parent } => {
            let cred = match current_file_credentials() { Ok(c) => c, Err(e) => return SyscallResult::Err(e) };
            let result = ufs_status(crate::fs::ufs::path::mkdir(mount, node, parent, resolved.final_name(), mode, &cred));
            if matches!(result, SyscallResult::Ok(_)) {
                tell_created(&resolved, true);
            }
            return result;
        }
        Target::Inode { .. } => return SyscallResult::Err(EEXIST as u64),
        Target::Virtual if resolved.is_mount_point() => return SyscallResult::Err(EEXIST as u64),
        Target::Virtual => return SyscallResult::Err(EPERM as u64),
        Target::Absent { mount, .. } => {
            if let Err(errno) = crate::fs::vfs::mount::may_write(mount.0) { return SyscallResult::Err(errno.into()); }
        }
    };

    // Create the directory on the correct filesystem
    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let (fs, parent, attrs) = match names::entry_dir(&resolved) {
        Ok(parent) => parent,
        Err(errno) => return SyscallResult::Err(errno.into()),
    };
    let acl = crate::fs::vfs::acl::access(&*fs, parent.ino, attrs.attrs, &cred);
    let gid = match super::fifo_policy::check_parent_edit(&attrs, &cred, None, acl.as_ref()) {
        Ok(gid) => gid,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // The caller supplies permission and sticky bits; directories inherit setgid.
    let (mode, inherit) = super::fifo_policy::creation_mode_in(
        attrs.attrs, mode & 0o1777, &cred, gid, attrs.attrs.permissions() & 0o2000 != 0,
    );
    let mkdir_result = fs.create(parent.ino, resolved.final_name(), NewNode::Directory {
        attrs: InodeAttrs::of(mode.into(), cred.euid, gid),
    }).and_then(|ino| match inherit {
        Some(bits) => crate::fs::vfs::acl::inherit(
            &*fs, parent.ino, resolved.final_name(), ino, cred.euid, crate::fs::vfs::acl::Created::Directory, bits,
        ).map(|()| ino),
        None => Ok(ino),
    }).and_then(|ino| settle_names(&parent, Some((ino, true))).map(|()| ino));

    match mkdir_result {
        Ok(inode_num) => {
            tell_created(&resolved, true);
            log::debug!(
                "sys_mkdir: successfully created directory {} (inode {})",
                path,
                inode_num
            );
            SyscallResult::Ok(0)
        }
        Err(e) => {
            log::debug!("sys_mkdir: failed: {:?}", e);
            SyscallResult::Err(e.into())
        }
    }
}

/// sys_symlink - Create a symbolic link
///
/// Creates a new symbolic link at linkpath pointing to target.
/// Unlike hard links, symbolic links can reference directories and
/// can cross filesystem boundaries (though in our case we only have ext2).
///
/// # Arguments
/// * `target` - The target path the symlink will point to (userspace pointer)
/// * `linkpath` - Path where the symlink will be created (userspace pointer)
///
/// # Returns
/// 0 on success, negative errno on failure
///
/// # Errors
/// * ENOENT - A component of linkpath's parent directory does not exist
/// * EEXIST - linkpath already exists
/// * ENOTDIR - A component of the path is not a directory
/// * ENOSPC - No space to create the symlink
/// * EIO - I/O error
pub fn sys_symlink(target: u64, linkpath: u64) -> SyscallResult {
    sys_symlink_from(target, AT_FDCWD, linkpath)
}
fn sys_symlink_from(target: u64, dirfd: i32, linkpath: u64) -> SyscallResult {
    use super::errno::{EEXIST, ENOENT, EPERM};
    use crate::fs::{attrs::InodeAttrs, vfs::{names, NewNode}};
    use super::userptr::copy_path_bytes_from_user;
    use crate::fs::namei::{FinalPart, Target};

    // Copy the target from userspace; it is stored as written.
    let target_str = match copy_path_bytes_from_user(target) {
        Ok(p) => p,
        Err(errno) => return SyscallResult::Err(errno),
    };
    if target_str.is_empty() {
        return SyscallResult::Err(ENOENT as u64);
    }
    let link = match resolve_user_create_at(dirfd, linkpath) {
        Ok(r) => r,
        Err(e) => return e,
    };

    log::debug!(
        "sys_symlink: target={}, linkpath={}",
        String::from_utf8_lossy(&target_str),
        String::from_utf8_lossy(&link.name)
    );

    if link.final_part != FinalPart::Name {
        return SyscallResult::Err(EEXIST as u64);
    }
    match link.target {
        Target::User { .. } => return SyscallResult::Err(EPERM as u64),
        Target::Inode { .. } => return SyscallResult::Err(EEXIST as u64),
        Target::Virtual if link.is_mount_point() => return SyscallResult::Err(EEXIST as u64),
        Target::Virtual => return SyscallResult::Err(EPERM as u64),
        // Only a directory is created at a name ending in `/`.
        Target::Absent { .. } if link.trailing_slash => return SyscallResult::Err(ENOENT as u64),
        Target::Absent { mount, .. } => {
            if let Err(errno) = crate::fs::vfs::mount::may_write(mount.0) { return SyscallResult::Err(errno.into()); }
        }
    };

    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let (fs, parent, attrs) = match names::entry_dir(&link) {
        Ok(parent) => parent,
        Err(errno) => return SyscallResult::Err(errno.into()),
    };
    let acl = crate::fs::vfs::acl::access(&*fs, parent.ino, attrs.attrs, &cred);
    let gid = match super::fifo_policy::check_parent_edit(&attrs, &cred, None, acl.as_ref()) {
        Ok(gid) => gid,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // Symlink permissions stay 0777, independent of the caller's umask.
    let symlink_result = fs.create(parent.ino, link.final_name(), NewNode::Symlink {
        attrs: InodeAttrs::of(0o777, cred.euid, gid),
        target: &target_str,
    }).and_then(|_| settle_names(&parent, None));

    match symlink_result {
        Ok(_) => {
            tell_created(&link, false);
            log::debug!(
                "sys_symlink: successfully created symlink {} -> {}",
                String::from_utf8_lossy(&link.name),
                String::from_utf8_lossy(&target_str)
            );
            SyscallResult::Ok(0)
        }
        Err(e) => {
            log::debug!(
                "sys_symlink: {} -> {} failed: errno={}",
                String::from_utf8_lossy(&link.name),
                String::from_utf8_lossy(&target_str),
                e.0
            );
            SyscallResult::Err(e.into())
        }
    }
}

/// sys_readlink - Read the target of a symbolic link
///
/// Reads the contents of the symbolic link (i.e., the path it points to)
/// and writes it to the provided buffer. The result is NOT null-terminated.
///
/// # Arguments
/// * `pathname` - Path to the symbolic link (userspace pointer)
/// * `buf` - Buffer to store the symlink target (userspace pointer)
/// * `bufsize` - Size of the buffer
///
/// # Returns
/// Number of bytes placed in buf on success, negative errno on failure
///
/// # Errors
/// * ENOENT - The symlink does not exist
/// * EINVAL - pathname is not a symbolic link
/// * EFAULT - Invalid buffer pointer
/// * EIO - I/O error
pub fn sys_readlink(pathname: u64, buf: u64, bufsize: u64) -> SyscallResult {
    sys_readlink_from(AT_FDCWD, pathname, buf, bufsize)
}
fn sys_readlink_from(dirfd: i32, pathname: u64, buf: u64, bufsize: u64) -> SyscallResult {
    use super::errno::{EFAULT, EINVAL};

    // A buffer of no bytes is EINVAL, as on Linux; a null one EFAULT.
    if bufsize == 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    if buf == 0 {
        return SyscallResult::Err(EFAULT as u64);
    }

    let path = match super::userptr::copy_path_bytes_from_user(pathname) {
        Ok(path) => path,
        Err(e) => return SyscallResult::Err(e),
    };
    let target = match readlink_target(dirfd, &path) {
        Ok(target) => target,
        Err(e) => return SyscallResult::Err(e),
    };
    let len = target.len().min(bufsize as usize);
    match super::userptr::write_user_bytes(buf, target.as_ptr(), len) {
        Ok(()) => SyscallResult::Ok(len as u64),
        Err(e) => SyscallResult::Err(e),
    }
}

fn readlink_target(dirfd: i32, path: &[u8]) -> Result<alloc::vec::Vec<u8>, u64> {
    use super::errno::{EINVAL, ENOENT};
    use crate::fs::{namei::Target, vfs::NodeKind};

    // An empty readlinkat name addresses the held link, even if its old
    // directory entry now points elsewhere.
    if path.is_empty() && dirfd != AT_FDCWD {
        let entry = super::metadata::descriptor_entry(dirfd)?;
        if entry.status_flags() & O_PATH != 0 {
            if let Some(node) = entry.namespace_node {
                return node.filesystem.readlink(node.ino).map_err(u64::from);
            }
            let mount = entry.mount().map(MountHold::id);
            if let FdKind::Ipc(object) = entry.kind {
                if let Some(file) = object.as_any().downcast_ref::<PathFile>()
                    .filter(|file| file.kind == S_IFLNK)
                {
                    return crate::fs::devfs::links::target(&file.path)
                        .unwrap_or_else(|| crate::fs::procfs::readlink(&file.path, mount));
                }
            }
        }
        return Err(ENOENT as u64);
    }
    let resolved = super::metadata::resolve_at(dirfd, path, false, &current_file_credentials()?)?;
    match resolved.target {
        Target::Virtual if resolved.name.starts_with(b"/dev/") => {
            crate::fs::devfs::links::target(resolved.virtual_path().unwrap_or(""))
                .unwrap_or(Err(EINVAL as u64))
        }
        Target::Virtual if resolved.name.starts_with(b"/proc/") || resolved.name.starts_with(b"/sys/") => {
            crate::fs::procfs::readlink(resolved.virtual_path().unwrap_or(""), resolved.virtual_mount)
        }
        Target::Inode { mount, ino, file_type: NodeKind::Symlink } => {
            Ok(crate::fs::vfs::mount::filesystem(mount.0)?.readlink(ino)?)
        }
        Target::Absent { .. } | Target::User { node: 0, .. } => Err(ENOENT as u64),
        _ => Err(EINVAL as u64),
    }
}

/// sys_access - Check user's permissions for a file
///
/// # Arguments
/// * `pathname` - Path to the file (userspace pointer to null-terminated string)
/// * `mode` - Access mode to check (R_OK=4, W_OK=2, X_OK=1, F_OK=0)
///
/// # Returns
/// 0 on success (access allowed), negative errno on failure
///
/// # Errors
/// * ENOENT - File does not exist
/// * EACCES - Access would be denied
/// * ENOTDIR - A component of path is not a directory
pub fn sys_access(pathname: u64, mode: u32) -> SyscallResult {
    sys_faccessat(AT_FDCWD, pathname, mode, 0)
}

fn access_resolved(
    resolved: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>,
    mode: u32,
    cred: &FileCredentials,
) -> SyscallResult {
    use super::errno::{EACCES, ENOENT};
    use crate::fs::namei::Target;
    match resolved.target {
        Target::User { mount, node, .. } => return match crate::fs::ufs::path::getattr(mount, node) {
            Ok(attr) if cred.may(crate::fs::ufs::path::attrs(attr), mode) => match crate::fs::ufs::may_write(mount) {
                Err(errno) if mode & 2 != 0 => SyscallResult::Err(errno),
                _ => SyscallResult::Ok(0),
            },
            Ok(_) => SyscallResult::Err(EACCES as u64),
            Err(e) => SyscallResult::Err(e),
        },
        Target::Inode { .. } => {},
        Target::Absent { .. } => return SyscallResult::Err(ENOENT as u64),
        Target::Virtual => {
            if let Some(held) = &resolved.held {
                // access(2), EPERM: the file is immutable, to root too.
                if mode & 2 != 0 && NamespaceFile::of(&held.kind).is_some() {
                    return SyscallResult::Err(super::errno::EPERM as u64);
                }
                let stat = match descriptor_stat(StatSource::Snapshot(held)) {
                    Ok(stat) => stat,
                    Err(errno) => return SyscallResult::Err(errno),
                };
                if mode & 2 != 0 && matches!(stat.st_mode & S_IFMT, S_IFREG | S_IFDIR) {
                    if let Err(errno) = resolved.may_change() {
                        return SyscallResult::Err(errno);
                    }
                }
                // A descriptor on a filesystem inode is checked as that inode,
                // with its access ACL (acl(5)).
                let node = held.namespace_node.clone()
                    .or_else(|| crate::fs::procfs::held_node(held).map(|(_, node)| node));
                if let Some(node) = node {
                    let attrs = match node.filesystem.getattr(node.ino) {
                        Ok(attrs) => attrs.attrs,
                        Err(errno) => return SyscallResult::Err(errno.into()),
                    };
                    return if crate::fs::vfs::acl::may(cred, node.filesystem.as_ref(), node.ino, attrs, mode) {
                        SyscallResult::Ok(0)
                    } else {
                        SyscallResult::Err(EACCES as u64)
                    };
                }
                let attrs = crate::fs::attrs::InodeAttrs::of(stat.st_mode, stat.st_uid, stat.st_gid);
                return if cred.may(attrs, mode) {
                    SyscallResult::Ok(0)
                } else {
                    SyscallResult::Err(EACCES as u64)
                };
            }
            let refused = || resolved.may_change().is_err_and(|_| {
                let kind = virtual_node::stat(resolved.virtual_path().unwrap_or("")).map(|stat| stat.st_mode & S_IFMT);
                matches!(kind, Ok(S_IFREG | S_IFDIR))
            });
            if mode & 2 != 0 && refused() {
                return SyscallResult::Err(super::errno::EROFS as u64);
            }
            if let Some(result) = crate::ipc::mqueue::dev::access_path(resolved.virtual_path().unwrap_or(""), mode, cred) {
                return result;
            }
            if let Some(result) = crate::ipc::shmem::access_path(resolved.virtual_path().unwrap_or(""), mode, cred) {
                return result;
            }
            if let Some(node) = resolved.virtual_path().and_then(crate::fs::procfs::bus::lookup) {
                if matches!(node, crate::fs::procfs::bus::Node::Descriptors(_)) {
                    let may = cred.may(crate::drivers::usbfs::attrs(), mode);
                    return if may { SyscallResult::Ok(0) } else { SyscallResult::Err(EACCES as u64) };
                }
                return if mode & 2 != 0 || (!node.directory() && mode & 1 != 0) {
                    SyscallResult::Err(EACCES as u64)
                } else { SyscallResult::Ok(0) };
            }
            if resolved.is_mount_point() && !resolved.is_virtual_file() || resolved.virtual_path().and_then(crate::fs::devfs::entries::folder).is_some() {
                return SyscallResult::Ok(0);
            }
            if let Some(device) = resolved.virtual_path().unwrap_or("").strip_prefix("/dev/") {
                let Some(device) = crate::fs::devfs::lookup(device) else {
                    return SyscallResult::Err(ENOENT as u64);
                };
                return if cred.may(device.device_type.attrs(), mode) {
                    SyscallResult::Ok(0)
                } else {
                    SyscallResult::Err(EACCES as u64)
                };
            }
            let path = resolved.virtual_path().unwrap_or("");
            if let Some(attrs) = crate::fs::procfs::receive_counters_attrs(path)
                .or_else(|| crate::fs::procfs::sysctl_attrs(path))
                .or_else(|| crate::fs::procfs::pid_setting_attrs(path))
                .or_else(|| crate::fs::procfs::sysfs::attrs(path))
            {
                // Root may override DAC but cannot make a constant tunable.
                return if (mode & 0o2 == 0 || attrs.permissions() & 0o200 != 0) && cred.may(attrs, mode) {
                    SyscallResult::Ok(0)
                } else {
                    SyscallResult::Err(EACCES as u64)
                };
            }
            return if crate::fs::procfs::lookup_by_path(path).is_some() {
                SyscallResult::Ok(0)
            } else {
                SyscallResult::Err(ENOENT as u64)
            };
        }
    };
    let Some((_, attrs)) = resolved.terminal_attrs else {
        return SyscallResult::Err(super::errno::EIO as u64);
    };
    // The resolution keeps no pin on the final inode, so its filesystem
    // comes from its mount.
    let acl = match &resolved.target {
        Target::Inode { mount, ino, .. } if crate::fs::vfs::acl::needed(attrs.attrs, cred) => {
            crate::fs::vfs::mount::filesystem(mount.0).ok()
                .and_then(|fs| crate::fs::vfs::acl::access(fs.as_ref(), *ino, attrs.attrs, cred))
        }
        _ => None,
    };
    if !cred.may_acl(attrs.attrs, acl.as_ref(), mode) {
        return SyscallResult::Err(EACCES as u64);
    }
    // access(2), EROFS: "Write permission was requested for a file on a
    // read-only filesystem." A device, FIFO, or socket is written elsewhere.
    use crate::fs::vfs::NodeKind;
    if mode & 2 != 0 && matches!(attrs.kind, NodeKind::Regular | NodeKind::Directory | NodeKind::Symlink) {
        let mount = resolved.mount().map_or(Ok(()), |mount| crate::fs::vfs::mount::may_write(mount.0));
        let read_only = resolved.handle().map_or(Ok(false), |node| node.filesystem.read_only());
        match mount.and(read_only) {
            Ok(false) => {}
            Ok(true) => return SyscallResult::Err(super::errno::EROFS as u64),
            Err(error) => return SyscallResult::Err(error.into()),
        }
    }
    SyscallResult::Ok(0)
}

/// Handle opening a device file from /dev/*
///
/// # Arguments
/// * `device_name` - Name of the device (without /dev/ prefix)
/// Handle opening a /proc file or directory
///
/// For directories (/proc, /proc/trace, /proc/[pid]), returns a ProcfsDirectory fd.
/// For files, generates the content at open time and stores it in a ProcfsFile fd.
///
/// The tests' control file is not opened again when there is no memory: an open of
/// it uses up the points it reports.
fn handle_procfs_open(path: &str, flags: u32, through: Option<&MountHold>, acted: &mut Acted) -> SyscallResult {
    if path.trim_end_matches('/') == "/proc/breenix/stage-control" {
        crate::memory::oom::only_once();
    }
    open_procfs(path, flags, through, acted)
}

fn open_procfs(path: &str, flags: u32, through: Option<&MountHold>, opened: &mut Acted) -> SyscallResult {
    use crate::ipc::fd::{FdKind, FileDescriptor};

    let normalized = path.trim_end_matches('/');

    if flags & (3 | O_TRUNC) != O_RDONLY && crate::fs::procfs::bus::lookup(normalized).is_some() {
        return SyscallResult::Err(super::errno::EROFS as u64);
    }
    // Replay is a live descriptor: check the latch and credentials at open and I/O.
    match crate::input::control::open(normalized) {
        Err(e) => return SyscallResult::Err(e),
        Ok(Some(file)) => {
            let entry = match FileDescriptor::try_opened(FdKind::Ipc(file), flags) {
                Ok(entry) => entry.on_mount(through.map(MountHold::same)),
                Err(e) => return SyscallResult::Err(e),
            };
            opened.on(&entry);
            let Some(tid) = crate::task::scheduler::current_thread_id() else {
                return SyscallResult::Err(3);
            };
            let mut guard = crate::process::manager();
            return match guard.as_mut().and_then(|pm| pm.find_process_by_thread_mut(tid)) {
                Some((_, process)) => match process.fd_table.alloc_with_entry(entry) {
                    Ok(fd) => SyscallResult::Ok(fd as u64),
                    Err(e) => SyscallResult::Err(e as u64),
                },
                None => SyscallResult::Err(3),
            };
        }
        Ok(None) => {}
    }

    // Check if this is a directory path
    // /proc itself is the root directory; for sub-paths, check if the entry is a directory type
    let directory_inode = if normalized == "/proc" {
        Some(0)
    } else {
        crate::fs::procfs::lookup_by_path(normalized)
            .filter(|entry| entry.entry_type.is_directory())
            .map(|entry| entry.entry_type.inode())
    };

    if let Some(inode) = directory_inode {
        if (normalized.starts_with("/proc/sys") || crate::fs::procfs::sysfs::contains(normalized))
            && flags & (3 | O_TRUNC) != O_RDONLY
        {
            return SyscallResult::Err(super::errno::EISDIR as u64);
        }
        let dir_path = match super::exec::copy_string(normalized) {
            Ok(path) => path,
            Err(errno) => return SyscallResult::Err(errno),
        };
        let fd_kind = FdKind::ProcfsDirectory {
            path: dir_path,
            inode,
            owner: crate::fs::procfs::owner(normalized),
        };
        let fd_entry = match FileDescriptor::try_opened(fd_kind, flags) {
            Ok(entry) => entry.on_mount(through.map(MountHold::same)),
            Err(e) => return SyscallResult::Err(e),
        };
        opened.on(&fd_entry);

        let thread_id = match crate::task::scheduler::current_thread_id() {
            Some(id) => id,
            None => return SyscallResult::Err(3), // ESRCH
        };
        let mut manager_guard = crate::process::manager();
        let process = match &mut *manager_guard {
            Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
                Some((_pid, p)) => p,
                None => return SyscallResult::Err(3),
            },
            None => return SyscallResult::Err(3),
        };

        return match process.fd_table.alloc_with_entry(fd_entry) {
            Ok(fd) => {
                log::debug!(
                    "handle_procfs_open: opened {} as directory fd={}",
                    normalized,
                    fd
                );
                SyscallResult::Ok(fd as u64)
            }
            Err(e) => SyscallResult::Err(e as u64),
        };
    }

    // Nobody is refused a file that is not there.
    let Some(entry) = crate::fs::procfs::file_entry(path) else {
        return SyscallResult::Err(super::errno::ENOENT as u64);
    };
    let attrs = crate::fs::procfs::receive_counters_attrs(normalized)
        .or_else(|| crate::fs::procfs::sysctl_attrs(normalized))
        .or_else(|| crate::fs::procfs::pid_setting_attrs(normalized))
        .or_else(|| crate::fs::procfs::sysfs::attrs(normalized));
    if let Some(attrs) = attrs {
        let cred = match current_file_credentials() {
            Ok(cred) => cred,
            Err(errno) => return SyscallResult::Err(errno),
        };
        if let Err(error) = check_open_access(attrs, flags, &cred) {
            return SyscallResult::Err(error);
        }
        if flags & (0x3 | O_TRUNC) != O_RDONLY {
            if attrs.permissions() & 0o200 == 0 {
                return SyscallResult::Err(super::errno::EROFS as u64);
            }
            if let Err(error) = crate::fs::procfs::may_open_to_write(entry.entry_type, &cred) {
                return SyscallResult::Err(error);
            }
        }
    } else if flags & (3 | O_TRUNC) != O_RDONLY {
        // The mode keeps out all but the superuser, whose write then fails (EIO).
        let (uid, gid) = crate::fs::procfs::owner(path);
        let attrs = crate::fs::attrs::InodeAttrs::of(virtual_node::proc_mode(normalized), uid, gid);
        if let Err(error) = current_file_credentials().and_then(|cred| check_open_access(attrs, flags, &cred)) {
            return SyscallResult::Err(error);
        }
    }

    let pids = match crate::fs::procfs::pids_of(through.map(MountHold::id)) {
        Ok(pids) => pids,
        Err(errno) => return SyscallResult::Err(errno),
    };
    if let Some(memory) = crate::fs::procfs::memory::open(&entry.entry_type) {
        let entry = match memory.and_then(|memory| FileDescriptor::try_opened(FdKind::Ipc(memory), flags)) {
            Ok(entry) => entry.on_mount(through.map(MountHold::same)),
            Err(errno) => return SyscallResult::Err(errno),
        };
        opened.on(&entry);
        let Some(tid) = crate::task::scheduler::current_thread_id() else {
            return SyscallResult::Err(super::errno::ESRCH as u64);
        };
        let mut guard = crate::process::manager();
        return match guard.as_mut().and_then(|manager| manager.find_process_by_thread_mut(tid)) {
            Some((_, process)) => match process.fd_table.alloc_with_entry(entry) {
                Ok(fd) => SyscallResult::Ok(fd as u64),
                Err(errno) => SyscallResult::Err(errno as u64),
            },
            None => SyscallResult::Err(super::errno::ESRCH as u64),
        };
    }
    // Regular file open
    let file = match crate::ipc::fd::ProcfsFile::open(
        entry.entry_type,
        entry.entry_type.inode(),
        attrs.map_or_else(|| virtual_node::proc_mode(normalized), |attrs| attrs.permissions()),
        attrs.map_or_else(|| crate::fs::procfs::owner(path), |attrs| (attrs.uid, attrs.gid)),
        flags & 3 != O_WRONLY,
        pids,
    ) {
        Ok(file) => file,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let fd_kind = match alloc::sync::Arc::try_new(file) {
        Ok(file) => FdKind::ProcfsFile(file),
        Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
    };
    // C2 has one probe-only writable object, using the existing descriptor I/O
    // boundary. Production kernels retain the ordinary read-only procfs path.
    #[cfg(all(target_arch="x86_64",feature="gt710_clock_probe"))]
    let fd_kind = if normalized=="/proc/gt710-clock" && flags&3!=0 {
        match crate::gk208::c2::descriptor() {
            Ok(file)=>FdKind::Ipc(file),Err(e)=>return SyscallResult::Err(e),
        }
    } else {fd_kind};
    let fd_entry = match FileDescriptor::try_opened(fd_kind, flags) {
        Ok(entry) => entry.on_mount(through.map(MountHold::same)),
        Err(e) => return SyscallResult::Err(e),
    };
    opened.on(&fd_entry);

    // Get current process
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => return SyscallResult::Err(3), // ESRCH
    };
    let mut manager_guard = crate::process::manager();
    let process = match &mut *manager_guard {
        Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
            Some((_pid, p)) => p,
            None => return SyscallResult::Err(3),
        },
        None => return SyscallResult::Err(3),
    };

    match process.fd_table.alloc_with_entry(fd_entry) {
        Ok(fd) => {
            log::debug!("handle_procfs_open: opened {} as fd={}", path, fd);
            SyscallResult::Ok(fd as u64)
        }
        Err(e) => SyscallResult::Err(e as u64),
    }
}

/// Whether `process` may read terminal `device`: the rule handle_devfs_open
/// states, shared with opens through /proc/<pid>/fd.
fn may_read_terminal(device: crate::fs::devfs::DeviceType, process: &crate::process::Process) -> bool {
    use crate::fs::devfs::DeviceType;
    process.cred.has(crate::process::capability::DAC_OVERRIDE, crate::process::user_ns::Over::First)
        || match device {
            DeviceType::Tty0 => false,
            DeviceType::Console | DeviceType::Vt(_) => device.terminal().is_some_and(|number| {
                process.ctty == Some(crate::tty::ctty::TtyId::Vt(number as u8))
            }),
            _ => true,
        }
}

/// * `flags` - Open flags. Every device descriptor records their access mode,
///   status flags and O_CLOEXEC.
///
/// # Returns
/// File descriptor on success, negative errno on failure
fn handle_devfs_open(
    device_name: &str,
    flags: u32,
    namespace_node: Option<crate::ipc::fd::MountedNode>,
    reserved: Option<ReservedSlot>,
    opened: &mut Acted,
) -> SyscallResult {
    use super::errno::ENOENT;
    use crate::fs::devfs;
    use crate::ipc::fd::FileDescriptor;

    log::debug!("handle_devfs_open: device_name={}", device_name);

    // Check for /dev/pts/* paths - route to devptsfs
    if device_name.starts_with("pts/") {
        let pty_name = &device_name[4..]; // Remove "pts/" prefix
        return handle_devpts_open(pty_name, flags, namespace_node, reserved, opened);
    }

    // Look up the device in static devfs
    let mut device = match devfs::lookup(device_name) {
        Some(d) => d,
        None => {
            log::debug!("handle_devfs_open: device not found: {}", device_name);
            return SyscallResult::Err(ENOENT as u64);
        }
    };

    if !device.device_type.is_writable() && flags & 3 != 0 {
        return SyscallResult::Err(13); // EACCES
    }
    // The node's owner, group and mode decide who may open it.
    let wanted = match flags & 3 {
        O_RDONLY => 4,
        O_WRONLY => 2,
        _ => 6,
    };
    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // The input event reader admits root, as its root 0600 node does, and the
    // seat's owner (`devfs::seat`); /dev/uinput stays root's, so only root injects.
    if device.device_type == devfs::DeviceType::InputEvents {
        let Some(admission) = devfs::seat::admit_to(device.device_type, &cred, wanted) else { return SyscallResult::Err(13) }; // EACCES
        return open_input(false, Some(admission), flags, namespace_node, reserved, opened);
    }
    // Sound and the host's clipboard are the seat's too. An assignment since the
    // admission ends their use as one after the open does.
    #[cfg(target_arch = "aarch64")]
    if matches!(device.device_type, devfs::DeviceType::Sound | devfs::DeviceType::HostClipboard) {
        let Some(admission) = devfs::seat::admit_to(device.device_type, &cred, wanted) else { return SyscallResult::Err(13) }; // EACCES
        if flags & O_DIRECTORY != 0 { return SyscallResult::Err(super::errno::ENOTDIR as u64); }
        crate::memory::oom::only_once();
        let made = if device.device_type == devfs::DeviceType::Sound {
            crate::sound::File::open(admission)
        } else {
            devfs::host_clipboard::File::open(admission)
        };
        return match made {
            Ok(object) => install_object(object, flags, namespace_node, reserved, opened),
            Err(e) => SyscallResult::Err(e),
        };
    }
    if let devfs::DeviceType::HidRaw(number) = device.device_type {
        let Some(admission) = devfs::seat::admit_to(device.device_type, &cred, wanted) else { return SyscallResult::Err(13) }; // EACCES
        if flags & O_DIRECTORY != 0 { return SyscallResult::Err(super::errno::ENOTDIR as u64); }
        return match crate::drivers::hidraw::File::open(number, admission) {
            Ok(object) => install_object(object, flags, namespace_node, reserved, opened),
            Err(e) => SyscallResult::Err(e),
        };
    }
    if !cred.may(device.device_type.attrs(), wanted) {
        return SyscallResult::Err(13); // EACCES
    }
    if device.device_type == devfs::DeviceType::Uinput {
        return open_input(true, None, flags, namespace_node, reserved, opened);
    }
    if device.device_type == devfs::DeviceType::Tunnel {
        if flags & O_DIRECTORY != 0 { return SyscallResult::Err(super::errno::ENOTDIR as u64); }
        return match crate::net::tunnel::File::open() {
            Ok(object) => install_object(object, flags, namespace_node, reserved, opened),
            Err(e) => SyscallResult::Err(e),
        };
    }
    // Others see the open of these: a writer's claim on a disk, a watchdog that
    // begins, and the place for a program that serves files.
    if devfs::disks::Node::of(device.device_type).is_some()
        || matches!(device.device_type, devfs::DeviceType::Watchdog | devfs::DeviceType::Ufs)
    {
        crate::memory::oom::only_once();
    }
    if devfs::disks::Node::of(device.device_type).is_some() {
        return open_disk(device.device_type, flags, namespace_node, reserved, opened);
    }
    if device.device_type == devfs::DeviceType::Ptmx {
        return open_ptmx(flags, namespace_node, reserved, opened);
    }
    if matches!(device.device_type, devfs::DeviceType::Watchdog | devfs::DeviceType::Ufs) {
        if flags & O_DIRECTORY != 0 { return SyscallResult::Err(super::errno::ENOTDIR as u64); }
        let watchdog = if device.device_type == devfs::DeviceType::Watchdog {
            use devfs::watchdog::File;
            if let Err(e) = File::prepare() { return SyscallResult::Err(e); }
            match alloc::sync::Arc::try_new(File::new()) {
                Ok(file) => Some(file),
                Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
            }
        } else {
            None
        };
        let object: alloc::sync::Arc<dyn crate::ipc::object::IpcFile> = match &watchdog {
            Some(file) => file.clone(),
            None => match crate::fs::ufs::Endpoint::open() {
                Ok(object) => object, Err(e) => return SyscallResult::Err(e),
            },
        };
        let entry = match FileDescriptor::try_opened(FdKind::Ipc(object), flags) {
            Ok(entry) => entry.with_inode(namespace_node), Err(e) => return SyscallResult::Err(e),
        };
        let Some(tid) = crate::task::scheduler::current_thread_id() else { return SyscallResult::Err(3); };
        let mut guard = crate::process::manager();
        return match guard.as_mut().and_then(|pm| pm.find_process_by_thread_mut(tid)) {
            Some((_, process)) => {
                let install = || install_descriptor(&mut process.fd_table, reserved, entry, opened);
                let result = match watchdog.as_ref() {
                    Some(file) => file.install(install),
                    None => install(),
                };
                match result {
                    Ok(fd) => SyscallResult::Ok(fd as u64),
                    Err(e) => SyscallResult::Err(e as u64),
                }
            }
            None => SyscallResult::Err(3),
        };
    }
    if let devfs::DeviceType::Vcs(n) | devfs::DeviceType::Vcsa(n) = device.device_type {
        let attributes = matches!(device.device_type, devfs::DeviceType::Vcsa(_));
        return open_vcs(usize::from(n), attributes, flags, namespace_node, reserved, opened);
    }

    // Get current process and allocate fd
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("handle_devfs_open: No current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    let mut manager_guard = crate::process::manager();
    let process = match &mut *manager_guard {
        Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
            Some((_, p)) => p,
            None => {
                log::error!(
                    "handle_devfs_open: Process not found for thread {}",
                    thread_id
                );
                return SyscallResult::Err(3); // ESRCH
            }
        },
        None => {
            log::error!("handle_devfs_open: Process manager not initialized");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    // /dev/tty names this process's controlling terminal, including a member
    // that explicitly detached while other members of its session retained it.
    if matches!(device.device_type, devfs::DeviceType::Tty) {
        use crate::tty::ctty::{TtyId, TtyRef};
        let Some(id) = process.ctty else {
            return SyscallResult::Err(6); // ENXIO
        };
        let Some(tty) = TtyRef::resolve(id) else {
            return SyscallResult::Err(6); // ENXIO
        };
        return match (id, tty) {
            (TtyId::Pty(_), TtyRef::Pty(pair)) => {
                return open_tty_slave(process, &pair, flags, namespace_node, reserved, opened);
            }
            // A virtual terminal: its own device, so reads, writes and the
            // open count are that terminal's (`docs/console/contract.md` 1.1).
            (TtyId::Vt(number), TtyRef::Vt(_)) => {
                device.device_type = devfs::DeviceType::Vt(number);
                let fd_kind = match FileDescriptor::try_opened(FdKind::Device(device.device_type), flags) {
                    Ok(entry) => entry.with_inode(namespace_node),
                    Err(e) => return SyscallResult::Err(e),
                };
                match install_descriptor(&mut process.fd_table, reserved, fd_kind, opened) {
                    Ok(fd) => SyscallResult::Ok(fd as u64),
                    Err(errno) => SyscallResult::Err(errno as u64),
                }
            }
            _ => SyscallResult::Err(6), // ENXIO
        };
    }

    // Numbered terminals may expose input only to their controlling session.
    // tty0 follows the foreground dynamically, so an unprivileged reader
    // cannot retain it across a switch to another session's login prompt.
    if flags & 3 != O_WRONLY && !may_read_terminal(device.device_type, process) {
        return SyscallResult::Err(13); // EACCES
    }

    if let devfs::DeviceType::Vt(n) = device.device_type {
        if let Err(e) = crate::tty::driver::open_vt(n as usize) {
            return SyscallResult::Err(e as u64);
        }
    }

    // Allocate file descriptor with Device kind
    let fd_kind = match FileDescriptor::try_opened(FdKind::Device(device.device_type), flags) {
        Ok(entry) => entry.with_inode(namespace_node),
        Err(e) => return SyscallResult::Err(e),
    };
    match install_descriptor(&mut process.fd_table, reserved, fd_kind, opened) {
        Ok(fd) => {
            // Debug level: written under the process manager (see sys_open).
            log::debug!(
                "handle_devfs_open: opened /dev/{} as fd {}",
                device_name,
                fd
            );
            SyscallResult::Ok(fd as u64)
        }
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

/// A pseudo-terminal slave's stat: its /dev/pts entry, owned as grantpt
/// left it.
fn fill_pty_slave_stat(stat: &mut Stat, pair: &crate::tty::pty::PtyPair) {
    let (uid, gid, mode) = pair.slave_owner();
    fill_times(stat, pair.times.shown());
    stat.st_dev = crate::fs::vfs::mount::DEVPTS_DEVICE;
    stat.st_ino = crate::fs::devptsfs::get_inode(pair.pty_num);
    stat.st_mode = S_IFCHR | mode;
    stat.st_uid = uid;
    stat.st_gid = gid;
    stat.st_nlink = 1;
    stat.st_rdev = make_dev(136, pair.pty_num as u64);
}

/// Handle opening a PTY slave device from /dev/pts/*
///
/// # Arguments
/// * `pty_name` - PTY number as string (e.g., "0", "1")
/// * `flags` - The caller's open flags. `O_NONBLOCK` and `O_CLOEXEC` are
///   recorded on the fd; the slave read path in `handlers.rs` tests
///   `status_flags & O_NONBLOCK` to decide between `EAGAIN` and blocking, so
///   dropping the flags here made a non-blocking slave impossible to open and
///   left that branch reachable only through `fcntl(F_SETFL)`.
///
/// # Returns
/// File descriptor on success, negative errno on failure
fn handle_devpts_open(
    pty_name: &str, flags: u32, namespace_node: Option<crate::ipc::fd::MountedNode>, reserved: Option<ReservedSlot>,
    opened: &mut Acted,
) -> SyscallResult {
    use super::errno::ENOENT;
    use crate::fs::devptsfs;
    use crate::ipc::fd::FileDescriptor;

    // Look up the PTY slave in devptsfs
    let pty_num = match devptsfs::lookup(pty_name) {
        Some(num) => num,
        None => {
            return SyscallResult::Err(ENOENT as u64);
        }
    };
    // Read before the process manager is taken: Credentials::current takes it.
    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(3); // ESRCH
    };

    let mut manager_guard = crate::process::manager();
    let Some((_, process)) = manager_guard
        .as_mut()
        .and_then(|manager| manager.find_process_by_thread_mut(thread_id))
    else {
        return SyscallResult::Err(3); // ESRCH
    };

    let prepared = match FileDescriptor::prepare_open(flags) {
        Ok(prepared) => prepared,
        Err(errno) => return SyscallResult::Err(errno),
    };

    // Hold a descriptor slot first, so that once the slave reference is
    // taken the install cannot fail. Then take the reference (EACCES for the
    // owner and mode grantpt set, EIO for a locked pair or a closed master),
    // and build the entry with the caller's status flags, so a slave opened
    // O_NONBLOCK reads non-blocking.
    let slot = match reserved {
        Some(slot) => Slot::Reserved(slot),
        None => match process.fd_table.try_reserve_slot() {
            Ok(fd) => Slot::Taken(fd),
            Err(errno) => return SyscallResult::Err(errno as u64),
        },
    };
    // A thread exec's kill marked is refused the install (DEV-101(5)). Asked in
    // the hold that installs, before the slave reference is taken, so the
    // install below is not refused with that reference held.
    if let Err(errno) = crate::ipc::fd::refuse_marked_installer() {
        slot.give_back(&mut process.fd_table);
        return SyscallResult::Err(errno as u64);
    }
    let pair = match crate::tty::pty::open_slave(pty_num, flags, &cred) {
        Ok(pair) => pair,
        Err(e) => {
            slot.give_back(&mut process.fd_table);
            return SyscallResult::Err(e as u64);
        }
    };
    let entry = prepared.finish(FdKind::PtySlave(pair.clone())).with_inode(namespace_node);
    opened.on(&entry);
    let fd = slot.install(&mut process.fd_table, entry);
    pair.mark_slave_opened();
    drop(manager_guard);
    crate::tty::ctty::acquire_on_open(&crate::tty::ctty::TtyRef::Pty(pair), flags);
    SyscallResult::Ok(fd as u64)
}

/// A descriptor slot held for a terminal open: the caller's (O_CREAT), or
/// one taken from the table. Either way the install cannot fail.
enum Slot {
    Reserved(ReservedSlot),
    Taken(i32),
}

impl Slot {
    /// Install `entry` in the held slot, under PROCESS_MANAGER.
    fn install(self, table: &mut crate::ipc::fd::FdTable, entry: crate::ipc::fd::FileDescriptor) -> i32 {
        let fd = match &self {
            Slot::Reserved(slot) => slot.fd,
            Slot::Taken(fd) => *fd,
        };
        match self {
            Slot::Reserved(slot) => {
                let _ = slot.install(table, entry);
            }
            Slot::Taken(fd) => {
                let _ = table.install_reserved(fd, entry);
            }
        }
        fd
    }

    /// Give the slot back, under PROCESS_MANAGER, for an open that failed.
    fn give_back(self, table: &mut crate::ipc::fd::FdTable) {
        let fd = match self {
            Slot::Reserved(slot) => {
                let fd = slot.fd;
                core::mem::forget(slot);
                fd
            }
            Slot::Taken(fd) => fd,
        };
        table.release_reserved(fd);
    }
}

/// Open /dev/ptmx: a new master. The pair and the descriptor entry are made
/// before the process manager is taken; the descriptor goes in the slot an
/// O_CREAT open holds, and keeps the device node's inode, so fstat reports
/// /dev/ptmx.
fn open_ptmx(
    flags: u32,
    namespace_node: Option<crate::ipc::fd::MountedNode>,
    reserved: Option<ReservedSlot>,
    opened: &mut Acted,
) -> SyscallResult {
    // The new terminal is there for others to see.
    crate::memory::oom::only_once();
    let (pair, entry) = match crate::tty::pty::new_master(flags) {
        Ok(made) => made,
        Err(e) => return SyscallResult::Err(e as u64),
    };
    let entry = entry.with_inode(namespace_node);
    let installed = match crate::task::scheduler::current_thread_id() {
        Some(thread_id) => {
            let mut manager_guard = crate::process::manager();
            match manager_guard
                .as_mut()
                .and_then(|manager| manager.find_process_by_thread_mut(thread_id))
            {
                Some((_, process)) => install_descriptor(&mut process.fd_table, reserved, entry, opened),
                None => Err(3), // ESRCH
            }
        }
        None => Err(3), // ESRCH
    };
    match installed {
        Ok(fd) => SyscallResult::Ok(fd as u64),
        Err(e) => {
            crate::tty::pty::close_master_ref(&pair);
            SyscallResult::Err(e as u64)
        }
    }
}

/// Each input open creates one independently queued reader or virtual device.
/// A reader is taken back when the seat is next assigned; `seat` is the
/// admission an event reader was opened under.
fn open_input(
    injector: bool, seat: Option<crate::fs::devfs::seat::Admission>, flags: u32,
    namespace_node: Option<crate::ipc::fd::MountedNode>, reserved: Option<ReservedSlot>, opened: &mut Acted,
) -> SyscallResult {
    if flags & O_DIRECTORY != 0 {
        return SyscallResult::Err(super::errno::ENOTDIR as u64);
    }
    // A reader begins with this open, and a device appears with it.
    crate::memory::oom::only_once();
    let file = match crate::input::stream::InputFile::open(injector) {
        Ok(file) => file,
        Err(e) => return SyscallResult::Err(e),
    };
    // The reader is registered, so an assignment from here on takes it
    // back; one since the admission has raised the generation instead.
    if seat.is_some_and(|admission| !admission.holds()) {
        return SyscallResult::Err(super::errno::EACCES as u64);
    }
    install_object(file, flags, namespace_node, reserved, opened)
}

/// Open a directory of /dev that holds one device, entered through the mount `through`.
fn open_folder(
    folder: &'static crate::fs::devfs::entries::Folder, flags: u32, through: Option<&MountHold>, opened: &mut Acted,
) -> SyscallResult {
    if flags & (3 | O_CREAT | O_TRUNC) != 0 {
        return SyscallResult::Err(super::errno::EISDIR as u64);
    }
    let Ok(directory) = alloc::sync::Arc::try_new(crate::fs::devfs::folder::Directory::open(folder)) else {
        return SyscallResult::Err(super::errno::ENOMEM as u64);
    };
    match crate::ipc::fd::FileDescriptor::try_opened(FdKind::Ipc(directory), flags) {
        Ok(entry) => install_entry(entry.on_mount(through.map(MountHold::same)), None, opened),
        Err(e) => SyscallResult::Err(e),
    }
}

/// Give the calling process a descriptor on a new open of `object`.
fn install_object(
    object: alloc::sync::Arc<dyn crate::ipc::object::IpcFile>, flags: u32,
    namespace_node: Option<crate::ipc::fd::MountedNode>, reserved: Option<ReservedSlot>, opened: &mut Acted,
) -> SyscallResult {
    match crate::ipc::fd::FileDescriptor::try_opened(FdKind::Ipc(object), flags) {
        Ok(entry) => install_entry(entry.with_inode(namespace_node), reserved, opened),
        Err(e) => SyscallResult::Err(e),
    }
}

fn install_entry(
    entry: crate::ipc::fd::FileDescriptor, reserved: Option<ReservedSlot>, opened: &mut Acted,
) -> SyscallResult {
    let Some(tid) = crate::task::scheduler::current_thread_id() else { return SyscallResult::Err(3); };
    let mut guard = crate::process::manager();
    match guard.as_mut().and_then(|pm| pm.find_process_by_thread_mut(tid)) {
        Some((_, process)) => match install_descriptor(&mut process.fd_table, reserved, entry, opened) {
            Ok(fd) => SyscallResult::Ok(fd as u64),
            Err(e) => SyscallResult::Err(e as u64),
        },
        None => SyscallResult::Err(3),
    }
}

/// A new open of a disk, partition, or loop device, whose permissions have been checked.
fn disk_descriptor(device: crate::fs::devfs::DeviceType, flags: u32) -> Result<crate::ipc::fd::FileDescriptor, u64> {
    let (writes, exclusive) = (flags & 3 != O_RDONLY, flags & O_EXCL != 0);
    let file = crate::fs::devfs::disk_file::DiskFile::open(device, writes, exclusive)?;
    crate::ipc::fd::FileDescriptor::try_opened(FdKind::Ipc(file), flags)
}

fn open_disk(
    device: crate::fs::devfs::DeviceType,
    flags: u32,
    namespace_node: Option<crate::ipc::fd::MountedNode>,
    reserved: Option<ReservedSlot>,
    opened: &mut Acted,
) -> SyscallResult {
    if flags & O_DIRECTORY != 0 {
        return SyscallResult::Err(super::errno::ENOTDIR as u64);
    }
    // open(2): with O_CREAT, O_EXCL asks for a new file, and this one exists.
    if flags & O_CREAT != 0 && flags & O_EXCL != 0 {
        return SyscallResult::Err(super::errno::EEXIST as u64);
    }
    let entry = match disk_descriptor(device, flags) {
        Ok(entry) => entry.with_inode(namespace_node),
        Err(e) => return SyscallResult::Err(e),
    };
    let Some(tid) = crate::task::scheduler::current_thread_id() else { return SyscallResult::Err(3); };
    let mut guard = crate::process::manager();
    match guard.as_mut().and_then(|pm| pm.find_process_by_thread_mut(tid)) {
        Some((_, process)) => match install_descriptor(&mut process.fd_table, reserved, entry, opened) {
            Ok(fd) => SyscallResult::Ok(fd as u64),
            Err(e) => SyscallResult::Err(e as u64),
        },
        None => SyscallResult::Err(3),
    }
}

/// Open a virtual terminal's screen, `/dev/vcs*` (`attributes` false) or
/// `/dev/vcsa*`, for terminal `vt` (1-based; 0 the foreground at each read).
/// Root only: the screens are owned by root with mode 0600.
fn open_vcs(
    vt: usize,
    attributes: bool,
    flags: u32,
    namespace_node: Option<crate::ipc::fd::MountedNode>,
    reserved: Option<ReservedSlot>,
    opened: &mut Acted,
) -> SyscallResult {
    use super::errno::EACCES;
    use crate::ipc::fd::FileDescriptor;
    match current_file_credentials() {
        Ok(cred) if cred.may(crate::fs::attrs::InodeAttrs::new(0o020600, 0, 0), 6) => {}
        Ok(_) => return SyscallResult::Err(EACCES as u64),
        Err(errno) => return SyscallResult::Err(errno),
    }
    let object = match alloc::sync::Arc::try_new(crate::console::vcs::VcsFile::new(vt, attributes)) {
        Ok(object) => object,
        Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
    };
    let entry = match FileDescriptor::try_opened(FdKind::Ipc(object), flags) {
        Ok(entry) => entry.with_inode(namespace_node),
        Err(e) => return SyscallResult::Err(e),
    };
    let Some(thread_id) = crate::task::scheduler::current_thread_id() else {
        return SyscallResult::Err(3); // ESRCH
    };
    let mut manager_guard = crate::process::manager();
    match manager_guard.as_mut().and_then(|manager| manager.find_process_by_thread_mut(thread_id)) {
        Some((_, process)) => match install_descriptor(&mut process.fd_table, reserved, entry, opened) {
            Ok(fd) => SyscallResult::Ok(fd as u64),
            Err(e) => SyscallResult::Err(e as u64),
        },
        None => SyscallResult::Err(3), // ESRCH
    }
}

/// Open the slave of `pair`, the caller's controlling terminal, for
/// /dev/tty. The descriptor is installed in a slot held before the slave
/// reference is taken; EIO once the master has closed. The caller holds the
/// process manager from controlling-terminal lookup through installation, so
/// vhangup cannot clear membership and revoke between lookup and stamping.
fn open_tty_slave(
    process: &mut crate::process::Process,
    pair: &alloc::sync::Arc<crate::tty::pty::PtyPair>,
    flags: u32,
    namespace_node: Option<crate::ipc::fd::MountedNode>,
    reserved: Option<ReservedSlot>,
    opened: &mut Acted,
) -> SyscallResult {
    use crate::ipc::fd::FileDescriptor;

    let entry = match FileDescriptor::try_opened(FdKind::PtySlave(pair.clone()), flags) {
        Ok(entry) => entry.with_inode(namespace_node),
        Err(e) => return SyscallResult::Err(e),
    };
    let slot = match reserved {
        Some(slot) => Slot::Reserved(slot),
        None => match process.fd_table.try_reserve_slot() {
            Ok(fd) => Slot::Taken(fd),
            Err(errno) => return SyscallResult::Err(errno as u64),
        },
    };
    // As in the /dev/pts open: refused before the slave reference is taken.
    if let Err(errno) = crate::ipc::fd::refuse_marked_installer() {
        slot.give_back(&mut process.fd_table);
        return SyscallResult::Err(errno as u64);
    }
    if let Err(e) = crate::tty::pty::reopen_slave(pair) {
        slot.give_back(&mut process.fd_table);
        return SyscallResult::Err(e as u64);
    }
    opened.on(&entry);
    let fd = slot.install(&mut process.fd_table, entry);
    pair.mark_slave_opened();
    SyscallResult::Ok(fd as u64)
}

/// Handle opening the /dev/pts directory itself
///
/// Returns a directory fd that can be used with getdents64 to list PTY slaves.
fn handle_devpts_directory_open(flags: u32, through: Option<&MountHold>, opened: &mut Acted) -> SyscallResult {
    use crate::ipc::fd::FileDescriptor;

    log::debug!("handle_devpts_directory_open: opening /dev/pts directory");

    // Get current process and allocate fd
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("handle_devpts_directory_open: No current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    let mut manager_guard = crate::process::manager();
    let process = match &mut *manager_guard {
        Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
            Some((_, p)) => p,
            None => {
                log::error!(
                    "handle_devpts_directory_open: Process not found for thread {}",
                    thread_id
                );
                return SyscallResult::Err(3); // ESRCH
            }
        },
        None => {
            log::error!("handle_devpts_directory_open: Process manager not initialized");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    // Allocate file descriptor with DevptsDirectory kind
    let fd_entry = match FileDescriptor::try_opened(FdKind::DevptsDirectory, flags) {
        Ok(entry) => entry.on_mount(through.map(MountHold::same)),
        Err(e) => return SyscallResult::Err(e),
    };
    opened.on(&fd_entry);
    match process.fd_table.alloc_with_entry(fd_entry) {
        Ok(fd) => {
            log::debug!("handle_devpts_directory_open: opened /dev/pts as fd {}", fd);
            SyscallResult::Ok(fd as u64)
        }
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

/// Handle opening the /dev directory itself
///
/// Returns a DevfsDirectory fd that can be used with getdents64.
///
/// # Arguments
/// * `_flags` - Open flags (O_DIRECTORY expected)
fn handle_devfs_directory_open(flags: u32, through: Option<&MountHold>, opened: &mut Acted) -> SyscallResult {
    use crate::ipc::fd::FileDescriptor;

    log::debug!("handle_devfs_directory_open: opening /dev directory");

    // Get current process and allocate fd
    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("handle_devfs_directory_open: No current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    let mut manager_guard = crate::process::manager();
    let process = match &mut *manager_guard {
        Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
            Some((_, p)) => p,
            None => {
                log::error!(
                    "handle_devfs_directory_open: Process not found for thread {}",
                    thread_id
                );
                return SyscallResult::Err(3); // ESRCH
            }
        },
        None => {
            log::error!("handle_devfs_directory_open: Process manager not initialized");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    // Allocate file descriptor with DevfsDirectory kind
    let fd_entry = match FileDescriptor::try_opened(FdKind::DevfsDirectory, flags) {
        Ok(entry) => entry.on_mount(through.map(MountHold::same)),
        Err(e) => return SyscallResult::Err(e),
    };
    opened.on(&fd_entry);
    match process.fd_table.alloc_with_entry(fd_entry) {
        Ok(fd) => {
            log::debug!("handle_devfs_directory_open: opened /dev as fd {}", fd);
            SyscallResult::Ok(fd as u64)
        }
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

/// Run `with` on the getdents64 cookie of a generated directory, which stays
/// with it until it returns (`OpenFileDescription::listing`). The process
/// manager must not be held.
fn with_cookie(
    description: &crate::ipc::fd::OpenFileDescription,
    with: impl FnOnce(&AtomicU64) -> SyscallResult,
) -> SyscallResult {
    match description.listing.enter() {
        Ok(_turn) => with(&description.stream_cursor),
        Err(error) => SyscallResult::Err(error),
    }
}

/// Takes the next entry of a generated directory, its name and what gives its
/// inode and type, and says whether there is room to go on.
type NextEntry<'a> = dyn FnMut(&[u8], &dyn Fn() -> (u64, u8)) -> Result<bool, u64> + 'a;

/// One getdents64 call of a generated directory, whose `list` gives each entry
/// in turn until there is no more room. `cookie` counts the entries before the
/// call. A buffer without room for the next entry is EINVAL (getdents(2)): 0
/// would say that no entry is left.
fn list_generated(
    cookie: &AtomicU64,
    dirp: u64,
    buffer_size: usize,
    list: impl FnOnce(&mut NextEntry) -> Result<(), u64>,
) -> SyscallResult {
    let start_position = cookie.load(Ordering::Acquire);
    // Stage all records before the copyout and directory position update.
    let mut records = alloc::vec::Vec::new();
    let mut new_position = start_position;
    let mut entry_index = 0u64;
    let listed = list(&mut |name, node| {
        entry_index += 1;
        if entry_index <= start_position {
            return Ok(true);
        }
        if super::staging::dirent64_len(name.len()) > buffer_size - records.len() {
            return if records.is_empty() { Err(super::errno::EINVAL as u64) } else { Ok(false) };
        }
        let (inode, dtype) = node();
        push_dirent64(&mut records, inode, entry_index as i64, dtype, name)?;
        new_position = entry_index;
        Ok(true)
    });
    if let Err(errno) = listed.and_then(|()| copy_dirents_to_user(dirp, &records)) {
        return SyscallResult::Err(errno);
    }
    cookie.store(new_position, Ordering::Release);
    SyscallResult::Ok(records.len() as u64)
}

/// Handle getdents64 for the /dev directory
///
/// Returns virtual directory entries for all registered devices.
fn handle_devfs_getdents64(cookie: &AtomicU64, dirp: u64, buffer_size: usize) -> SyscallResult {
    // The stable /dev directory inode, and the root directory's.
    const DOTS: [(&str, u64); 2] = [(".", 1), ("..", 2)];
    list_generated(cookie, dirp, buffer_size, |entry| {
        let devices = crate::fs::devfs::directory_entries()?;
        for (name, inode) in DOTS {
            if !entry(name.as_bytes(), &|| (inode, DT_DIR))? {
                return Ok(());
            }
        }
        for device in &devices {
            if !entry(device.name.as_bytes(), &|| (device.ino, device.kind))? {
                break;
            }
        }
        Ok(())
    })
}

/// Handle getdents64 for the /dev/pts directory
///
/// Returns virtual directory entries for all active and unlocked PTY slaves.
fn handle_devpts_getdents64(cookie: &AtomicU64, dirp: u64, buffer_size: usize) -> SyscallResult {
    use crate::fs::devptsfs;
    // Inode 1 is /dev/pts itself, and 0 its parent /dev.
    const DOTS: [(&str, u64); 2] = [(".", 1), ("..", 0)];
    list_generated(cookie, dirp, buffer_size, |entry| {
        for (name, inode) in DOTS {
            if !entry(name.as_bytes(), &|| (inode, DT_DIR))? {
                return Ok(());
            }
        }
        let mut after = None;
        while let Some(slave) = devptsfs::next_entry(after) {
            after = Some(slave.pty_num);
            if !entry(slave.name(&mut [0u8; 10]), &|| (slave.inode, DT_CHR))? {
                break;
            }
        }
        Ok(())
    })
}

/// Handle getdents64 for /proc directories
///
/// Returns virtual directory entries for procfs. Handles:
/// - "/proc" - top-level directory (static entries + PID directories)
/// - "/proc/trace" - trace subdirectory
/// - "/proc/net" - network subdirectory
/// - "/proc/[pid]" - per-process directory
fn handle_procfs_getdents64(
    cookie: &AtomicU64, dirp: u64, buffer_size: usize, dir_path: &str, pids: &crate::process::pid_ns::PidNs,
) -> SyscallResult {
    use alloc::string::String;
    use alloc::vec::Vec;

    // Get the list of entries for this directory
    let listed: Vec<String> = if dir_path == "/proc" {
        match crate::fs::procfs::list_entries(pids) {
            Ok(entries) => entries,
            Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
        }
    } else if let Some(entries) = crate::fs::procfs::bus::list(dir_path)
        .or_else(|| crate::fs::procfs::sysfs::list(dir_path))
    {
        match entries {
            Ok(names) => names,
            Err(e) => return SyscallResult::Err(e.unsigned_abs() as u64),
        }
    } else if dir_path == "/proc/net" {
        match crate::fs::procfs::list_net_entries() {
            Ok(entries) => entries,
            Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
        }
    } else if dir_path == "/proc/net/bonding" {
        match crate::fs::procfs::list_bonds() {
            Ok(entries) => entries,
            Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
        }
    } else if let Some(listed) = crate::fs::procfs::list_held(dir_path) {
        match listed {
            Ok(v) => v,
            Err(e) => return SyscallResult::Err(e),
        }
    } else if let Some(listed) = crate::fs::procfs::list_task_entries(dir_path, pids) {
        match listed {
            Ok(entries) => entries,
            Err(_) => return SyscallResult::Err(super::errno::ENOMEM as u64),
        }
    } else {
        Vec::new()
    };
    // A process directory lists its fixed entries.
    let pid_dir = dir_path
        .strip_prefix("/proc/")
        .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()));
    let fixed: &[&str] = if pid_dir {
        crate::fs::procfs::PID_DIR_ENTRIES
    } else if dir_path == "/proc/block" {
        &["cache"]
    } else if dir_path == "/proc/xhci" {
        &crate::fs::procfs::XHCI_DIR_ENTRIES
    } else if dir_path == "/proc/pressure" {
        &crate::fs::procfs::PRESSURE_DIR_ENTRIES
    } else if dir_path == "/proc/driver" {
        &crate::fs::procfs::DRIVER_DIR_ENTRIES
    } else if dir_path == "/proc/tty" {
        &["driver"]
    } else if dir_path == "/proc/tty/driver" {
        &["serial"]
    } else if dir_path == "/proc/breenix" {
        &["testing", "ext2", "frames", "pci-drivers"]
    } else if dir_path == "/proc/console" || (cfg!(target_arch = "x86_64") && dir_path == "/proc/fbcon") {
        &["check"]
    } else {
        &[]
    };
    let trace = if dir_path == "/proc/trace" {
        match crate::fs::procfs::list_trace_entries() {
            Ok(entries) => entries,
            Err(errno) => return SyscallResult::Err(errno as u64),
        }
    } else {
        Vec::new()
    };
    let names = [".", ".."].into_iter()
        .chain(listed.iter().map(String::as_str))
        .chain(crate::fs::procfs::sysctl::Sys::children(dir_path).map(|node| node.name()))
        .chain(trace)
        .chain(fixed.iter().copied());

    list_generated(cookie, dirp, buffer_size, |entry| {
        for name in names {
            let node = || match name {
                "." => (0, DT_DIR),  // inode 0 for this directory
                ".." => (2, DT_DIR), // inode 2 = root directory
                _ => match crate::fs::procfs::directory_child(dir_path, name, pids) {
                    Some(entry) if entry.is_directory() => (entry.inode(), DT_DIR),
                    Some(entry) if entry.is_link() => (entry.inode(), DT_LNK),
                    Some(entry) if entry.is_device() => (entry.inode(), DT_CHR),
                    Some(entry) => (entry.inode(), DT_REG),
                    None => (0, DT_REG),
                },
            };
            if !entry(name.as_bytes(), &node)? {
                break;
            }
        }
        Ok(())
    })
}

/// sys_getcwd - Get current working directory
///
/// Writes the physical absolute pathname of the current working directory,
/// with its terminating NUL, to `buf`.
///
/// # Arguments
/// * `buf` - Buffer to store the path (userspace pointer)
/// * `size` - Size of the buffer
///
/// # Returns
/// The number of bytes written, NUL included (the Linux syscall ABI), or a
/// negative errno
///
/// # Errors
/// * EFAULT - Invalid buffer pointer
/// * ERANGE - Buffer too small for the pathname and its NUL
/// * ENOENT - The working directory no longer has a name
pub fn sys_getcwd(buf: u64, size: u64) -> SyscallResult {
    use super::errno::{EFAULT, ERANGE};

    log::debug!("sys_getcwd: buf={:#x}, size={}", buf, size);

    // Validate buffer pointer
    if buf == 0 {
        return SyscallResult::Err(EFAULT as u64);
    }

    // The pathname is derived from the working directory itself, after the
    // process manager is released: the walk reads the filesystem, and the
    // user buffer may be a CoW page whose fault handler takes the manager.
    let dir = crate::fs::namei::current_working_dir();
    let mut bytes = match crate::fs::namei::working_dir_path_bytes(&dir) {
        Ok(path) => path,
        Err(errno) => return SyscallResult::Err(errno),
    };
    if bytes.try_reserve(1).is_err() { return SyscallResult::Err(super::errno::ENOMEM as u64); }
    super::staging::push_reserved(&mut bytes, 0);

    // Nothing is written unless the whole pathname and its NUL fit.
    if bytes.len() > size as usize {
        log::debug!("sys_getcwd: buffer too small ({} < {})", size, bytes.len());
        return SyscallResult::Err(ERANGE as u64);
    }
    if let Err(errno) = super::userptr::write_user_bytes(buf, bytes.as_ptr(), bytes.len()) {
        return SyscallResult::Err(errno);
    }

    // The Linux syscall returns the length of the buffer used, NUL included.
    SyscallResult::Ok(bytes.len() as u64)
}

/// sys_chdir - Change current working directory
///
/// Changes the current working directory to the specified path.
///
/// # Arguments
/// * `pathname` - Path to the new working directory (userspace pointer)
///
/// # Returns
/// 0 on success, negative errno on failure
///
/// # Errors
/// * ENOENT - Directory does not exist
/// * ENOTDIR - Path is not a directory
/// * EACCES - Permission denied
/// * EIO - I/O error
pub fn sys_chdir(pathname: u64) -> SyscallResult {
    let path = match super::userptr::copy_path_bytes_from_user(pathname) {
        Ok(path) => path,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let resolved = match crate::fs::namei::resolve_bytes(&path, true) {
        Ok(resolved) => resolved,
        Err(errno) => return SyscallResult::Err(errno),
    };

    match crate::fs::namei::working_dir(&resolved).and_then(|dir| Ok((dir, current_file_credentials()?))) {
        Ok((dir, cred)) => enter_working_dir(dir, &cred),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// sys_fchdir - Change current working directory to an open directory
///
/// # Errors
/// * EBADF - `fd` is not an open descriptor
/// * ENOTDIR - `fd` does not refer to a directory
/// * EACCES - The caller may not search the directory
pub fn sys_fchdir(fd: u64) -> SyscallResult {
    match super::metadata::directory_and_credentials(fd as i32) {
        Ok((dir, cred)) => enter_working_dir(dir, &cred),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// Make `dir` the calling process's working directory, as chdir and fchdir
/// do once they hold it: the caller must be able to search it. Every thread
/// that shares the working directory moves with it.
fn enter_working_dir(dir: crate::fs::namei::WorkingDir, cred: &FileCredentials) -> SyscallResult {
    let dir = match crate::fs::namei::HeldDir::new(dir) {
        Ok(dir) => dir,
        Err(errno) => return SyscallResult::Err(errno),
    };
    if let Err(errno) = crate::fs::namei::may_search(&dir, cred) {
        return SyscallResult::Err(errno);
    }

    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(id) => id,
        None => {
            log::error!("chdir: No current thread");
            return SyscallResult::Err(3); // ESRCH
        }
    };

    // Update the process's cwd. The directory it replaces is released when
    // the manager is, so its handle is not dropped under the lock.
    let previous = {
        let mut manager_guard = crate::process::manager();
        let process = match &mut *manager_guard {
            Some(manager) => match manager.find_process_by_thread_mut(thread_id) {
                Some((_, p)) => p,
                None => {
                    log::error!("chdir: Process not found for thread {}", thread_id);
                    return SyscallResult::Err(3); // ESRCH
                }
            },
            None => {
                log::error!("chdir: Process manager not initialized");
                return SyscallResult::Err(3); // ESRCH
            }
        };
        process.cwd.replace(dir)
    };
    drop(previous);
    SyscallResult::Ok(0)
}

/// Handle opening a FIFO (named pipe)
///
/// # Arguments
/// * `path` - Absolute path to the FIFO
/// * `flags` - Open flags (O_RDONLY, O_WRONLY, O_RDWR, O_NONBLOCK, etc.)
///
/// # Returns
/// File descriptor on success, negative errno on failure
fn handle_fifo_open(
    path: &str,
    flags: u32,
    entry: alloc::sync::Arc<spin::Mutex<crate::ipc::fifo::FifoEntry>>,
    hold: Option<MountHold>,
    reserved: Option<ReservedSlot>,
    opened: &mut Acted,
) -> SyscallResult {
    use super::errno::EINTR;
    use crate::ipc::fd::status_flags;
    use crate::ipc::fifo::{
        abandon_fifo_open, open_fifo_read, open_fifo_readwrite, open_fifo_write, recheck_fifo_open,
        FifoOpenResult, PendingFifoOpen,
    };

    let access_mode = flags & 3; // O_RDONLY=0, O_WRONLY=1, O_RDWR=2
    let nonblock = (flags & status_flags::O_NONBLOCK) != 0;

    log::debug!(
        "handle_fifo_open: path={}, access_mode={}, nonblock={}",
        path,
        access_mode,
        nonblock
    );

    if access_mode == 3 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    let for_write = access_mode == O_WRONLY;

    let thread_id = match crate::task::scheduler::current_thread_id() {
        Some(tid) => tid,
        None => return SyscallResult::Err(3), // ESRCH
    };

    let user = match super::pipe::current_pipe_user() {
        Ok(user) => user,
        Err(errno) => return SyscallResult::Err(errno),
    };

    // From the moment the open takes its reader or writer reference until a
    // descriptor owns it or the row records it (`PendingFifoOpen`), a SIGKILL
    // that terminated this thread would leave the reference counted for
    // good. Inside a kill-custody section the kill is left pending instead,
    // and ends the wait below.
    let Some(custody) = crate::task::thread::KillCustody::try_enter() else {
        // A kill has claimed this thread; it takes no reference.
        return SyscallResult::Err(EINTR as u64);
    };

    let slot = match reserved.map_or_else(ReservedSlot::take, Ok) {
        Ok(slot) => slot,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let prepared = match crate::ipc::fd::FileDescriptor::prepare_open(flags) {
        Ok(prepared) => prepared,
        Err(errno) => return SyscallResult::Err(errno),
    };
    if !nonblock && access_mode != O_RDWR {
        let ready = crate::process::with_process_manager(|manager| {
            let (_, process) = manager.find_process_by_thread_mut(thread_id).ok_or(3u64)?;
            process.pending_fifo_opens.try_reserve(1).map_err(|_| 12u64)
        })
        .unwrap_or(Err(3));
        if let Err(errno) = ready {
            return SyscallResult::Err(errno);
        }
    }

    // Attempt to open the FIFO. The other side sees this one from here on.
    crate::memory::oom::only_once();
    let result = if access_mode == O_RDWR {
        open_fifo_readwrite(&entry, user)
    } else if for_write {
        open_fifo_write(&entry, user, nonblock)
    } else {
        open_fifo_read(&entry, user, nonblock)
    };

    match result {
        FifoOpenResult::Ready(buffer) => {
            let open = PendingFifoOpen {
                tid: thread_id,
                entry,
                for_write,
            };
            let result = install_fifo_descriptor(path, flags, open, buffer, false, hold, slot, prepared, opened);
            drop(custody);
            result
        }
        FifoOpenResult::Block => {
            // Need to block waiting for the other end
            // Following the TCP blocking pattern with proper HLT loop
            let mut open = Some(PendingFifoOpen {
                tid: thread_id,
                entry: entry.clone(),
                for_write,
            });
            let recorded = crate::process::with_process_manager(|manager| {
                let (_, process) = manager.find_process_by_thread_mut(thread_id).ok_or(3u64)?;
                if let Some(open) = open.take() {
                    super::staging::push_reserved(&mut process.pending_fifo_opens, open);
                }
                Ok::<(), u64>(())
            })
            .unwrap_or(Err(3));
            if let Err(e) = recorded {
                if let Some(open) = open {
                    abandon_fifo_open(&open);
                }
                return SyscallResult::Err(e);
            }
            if let Some(open) = open {
                abandon_fifo_open(&open);
                return SyscallResult::Err(3); // ESRCH
            }
            drop(custody);

            log::debug!(
                "handle_fifo_open: thread {} blocking for {} end on {}",
                thread_id,
                if for_write { "reader" } else { "writer" },
                path
            );

            // A wake only means "look again". The open completes once a
            // partner has opened the other end since we blocked, even if it
            // has closed again by the time we run (`recheck_fifo_open`). A
            // signal, or a wake left over from an earlier wait of this thread
            // (a block-request completion buffered for it after it had
            // already seen the request finish), ends the HLT loop below with
            // no partner yet; the open is still on its waiter list and keeps
            // waiting. It used to fail with EAGAIN in both cases while still
            // counted as a reader or writer, so the peer that opened later
            // saw a partner that would never do I/O.
            let buffer = loop {
                // Block the current thread AND set blocked_in_syscall flag.
                // CRITICAL: Setting blocked_in_syscall is essential because:
                // 1. The thread will enter a kernel-mode HLT loop below
                // 2. If a context switch happens while in HLT, the scheduler sees
                //    from_userspace=false (kernel mode) but blocked_in_syscall tells
                //    it to save/restore kernel context, not userspace context
                crate::task::scheduler::with_current(|sched| {
                    sched.block_current_in_syscall();
                });

                // CRITICAL RACE CONDITION FIX:
                // Check if other end opened AGAIN after setting Blocked state.
                // The other end might have opened between:
                //   - when the open (or the last recheck) returned Block
                //   - when we set thread state to Blocked
                // A wake in that window finds nothing to unblock.
                let checked = recheck_fifo_open(&entry, for_write);
                if let FifoOpenResult::Error(e) = checked {
                    return fail_pending_fifo_open(thread_id, &entry, e as u64);
                }
                if let FifoOpenResult::Ready(buffer) = checked {
                    log::debug!(
                        "FIFO: Thread {} caught race - other end opened during block setup",
                        thread_id
                    );
                    // Other end opened during the race window - unblock and complete
                    crate::task::scheduler::with_current(|sched| {
                        if let Some(thread) = sched.current_thread_mut() {
                            thread.blocked_in_syscall = false;
                            thread.set_ready();
                        }
                    });
                    break buffer;
                }

                // Preemption stays disabled until the signal check below has run (#1230):
                // see `blocking_io::wait_prepared`.

                // HLT loop - wait for timer interrupt which will switch to another thread
                // The other end's open unblocks this thread.
                loop {
                    // Check for pending signals that should interrupt this syscall
                    if let Some(e) = crate::syscall::check_signals_for_restartable_wait() {
                        // Signal pending - clean up thread state and return EINTR
                        crate::task::scheduler::with_current(|sched| {
                            if let Some(thread) = sched.current_thread_mut() {
                                thread.blocked_in_syscall = false;
                                thread.set_ready();
                            }
                        });
                        // Give the reference back unless the row's exit
                        // already has.
                        let pending = crate::process::with_process_manager(|manager| {
                            manager.find_process_by_thread_mut(thread_id).and_then(
                                |(_, process)| process.take_pending_fifo_open(thread_id, &entry),
                            )
                        })
                        .flatten();
                        if let Some(open) = pending {
                            abandon_fifo_open(&open);
                        }
                        log::debug!(
                            "handle_fifo_open: Thread {} interrupted by signal (EINTR)",
                            thread_id
                        );
                        return SyscallResult::Err(e as u64);
                    }

                    crate::per_cpu::preemption_release();
                    crate::task::scheduler::yield_current();
                    crate::arch_halt_while_blocked();
                    crate::per_cpu::preemption_hold();

                    // Check if we were unblocked (thread state changed from Blocked)
                    let still_blocked = crate::task::scheduler::with_current(|sched| {
                        if let Some(thread) = sched.current_thread_mut() {
                            thread.state == crate::task::thread::ThreadState::Blocked
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);

                    if !still_blocked {
                        log::debug!("FIFO: Thread {} woken from blocking", thread_id);
                        break;
                    }
                    // else: still blocked, continue HLT loop
                }

                // Clear blocked_in_syscall now that we're resuming normal syscall execution
                crate::task::scheduler::with_current(|sched| {
                    if let Some(thread) = sched.current_thread_mut() {
                        thread.blocked_in_syscall = false;
                    }
                });
                // Start a fresh quantum after a long blocking wait. A
                // reschedule requested since the wake stays pending for the
                // syscall return (#1753).
                #[cfg(target_arch = "x86_64")]
                crate::interrupts::timer::reset_quantum();
                #[cfg(target_arch = "aarch64")]
                {}

                let checked = recheck_fifo_open(&entry, for_write);
                if let FifoOpenResult::Error(e) = checked {
                    return fail_pending_fifo_open(thread_id, &entry, e as u64);
                }
                if let FifoOpenResult::Ready(buffer) = checked {
                    break buffer;
                }
            };

            let open = PendingFifoOpen {
                tid: thread_id,
                entry,
                for_write,
            };
            install_fifo_descriptor(path, flags, open, buffer, true, hold, slot, prepared, opened)
        }
        FifoOpenResult::Error(errno) => {
            // Refused before taking a reference.
            drop(custody);
            log::debug!("handle_fifo_open: error {}", errno);
            SyscallResult::Err(errno as u64)
        }
    }
}

fn fail_pending_fifo_open(
    tid: u64,
    entry: &alloc::sync::Arc<spin::Mutex<crate::ipc::fifo::FifoEntry>>,
    error: u64,
) -> SyscallResult {
    crate::task::scheduler::with_current(|sched| {
        if let Some(thread) = sched.current_thread_mut() {
            thread.blocked_in_syscall = false;
            thread.set_ready();
        }
    });
    let open = crate::process::with_process_manager(|manager| {
        manager
            .find_process_by_thread_mut(tid)
            .and_then(|(_, p)| p.take_pending_fifo_open(tid, entry))
    })
    .flatten();
    if let Some(open) = open {
        crate::ipc::fifo::abandon_fifo_open(&open);
    }
    SyscallResult::Err(error)
}
fn abandon_open_with_flags(open: &crate::ipc::fifo::PendingFifoOpen, flags: u32) {
    let both = if flags & 3 == O_RDWR {
        open.entry.lock().buffer.clone()
    } else {
        None
    };
    crate::ipc::fifo::abandon_fifo_open(open);
    if let Some(buffer) = both {
        crate::ipc::fifo::close_fifo_write(&open.entry);
        let notifications = buffer.lock().close_write();
        notifications.deliver();
    }
}

/// Install the descriptor for a FIFO open that holds its reader or writer
/// reference, or give the reference back if no descriptor can be installed.
///
/// `recorded` is true for an open that blocked: its `PendingFifoOpen` record
/// is on the row, and is taken off in the same PROCESS_MANAGER hold that
/// installs the descriptor, so the row's exit finds either the record or the
/// descriptor and releases the reference exactly once. A missing record means
/// the exit got there first. An unrecorded open must be called inside
/// a kill-custody section.
fn install_fifo_descriptor(
    path: &str,
    flags: u32,
    open: crate::ipc::fifo::PendingFifoOpen,
    buffer: alloc::sync::Arc<spin::Mutex<crate::ipc::pipe::PipeBuffer>>,
    recorded: bool,
    hold: Option<MountHold>,
    slot: ReservedSlot,
    prepared: crate::ipc::fd::PreparedOpen,
    opened: &mut Acted,
) -> SyscallResult {
    use super::errno::EINTR;
    use crate::ipc::fd::FdKind;
    use alloc::string::String;

    enum Install {
        Installed(i32),
        Released,
        Refused(u64),
    }

    // A recorded open is outside any custody section while it waits. Once
    // its record is off the row and before the descriptor is installed, a
    // kill must not take it, or nothing would give the reference back.
    let custody = if recorded {
        match crate::task::thread::KillCustody::try_enter() {
            Some(custody) => Some(custody),
            // A kill has claimed this thread; the row's exit gives the
            // reference back through the record.
            None => return SyscallResult::Err(EINTR as u64),
        }
    } else {
        None
    };

    let kind = if flags & 3 == O_RDWR {
        FdKind::FifoReadWrite(String::new(), buffer, open.entry.clone())
    } else if open.for_write {
        FdKind::FifoWrite(String::new(), buffer, open.entry.clone())
    } else {
        FdKind::FifoRead(String::new(), buffer, open.entry.clone())
    };
    let fd_entry = prepared.finish(kind).on_mount(hold);
    opened.on(&fd_entry);
    let mut slot = Some(slot);

    let outcome = crate::process::with_process_manager(|manager| {
        let Some((_, process)) = manager.find_process_by_thread_mut(open.tid) else {
            return Install::Refused(3); // ESRCH
        };
        if recorded
            && process
                .take_pending_fifo_open(open.tid, &open.entry)
                .is_none()
        {
            return Install::Released;
        }
        match slot.take().expect("held FIFO slot").install(&mut process.fd_table, fd_entry) {
            Ok(fd) => Install::Installed(fd),
            Err(e) => Install::Refused(e as u64),
        }
    })
    .unwrap_or(Install::Refused(3)); // ESRCH

    let result = match outcome {
        Install::Installed(fd) => {
            log::debug!(
                "handle_fifo_open: opened FIFO {} as fd {} ({})",
                path,
                fd,
                if open.for_write { "write" } else { "read" }
            );
            SyscallResult::Ok(fd as u64)
        }
        Install::Released => SyscallResult::Err(EINTR as u64),
        Install::Refused(errno) => {
            abandon_open_with_flags(&open, flags);
            SyscallResult::Err(errno)
        }
    };
    drop(custody);
    result
}

#[cfg(feature = "profile")]
pub(crate) mod stat_measurement {
    use core::sync::atomic::{AtomicU64, Ordering};

    static CACHE_ONLY: AtomicU64 = AtomicU64::new(0);
    static CACHE_ONLY_NS: AtomicU64 = AtomicU64::new(0);
    static WALKED: AtomicU64 = AtomicU64::new(0);
    static WALKED_NS: AtomicU64 = AtomicU64::new(0);

    fn timestamp() -> u64 {
        let (seconds, nanos) = crate::time::get_monotonic_time_ns();
        seconds as u64 * 1_000_000_000 + nanos as u64
    }

    pub(crate) struct StatMeasurement {
        started: u64,
        cache_only: bool,
    }

    impl StatMeasurement {
        pub(crate) fn start() -> Self {
            Self { started: timestamp(), cache_only: false }
        }

        pub(crate) fn cache_only(&mut self) {
            self.cache_only = true;
        }
    }

    impl Drop for StatMeasurement {
        fn drop(&mut self) {
            let elapsed = timestamp().saturating_sub(self.started);
            let (count, total) = if self.cache_only {
                (&CACHE_ONLY, &CACHE_ONLY_NS)
            } else {
                (&WALKED, &WALKED_NS)
            };
            total.fetch_add(elapsed, Ordering::Relaxed);
            count.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn stat_counters() -> (u64, u64, u64, u64) {
        (
            CACHE_ONLY.load(Ordering::Relaxed),
            CACHE_ONLY_NS.load(Ordering::Relaxed),
            WALKED.load(Ordering::Relaxed),
            WALKED_NS.load(Ordering::Relaxed),
        )
    }
}

#[derive(Clone, Copy)]
enum StatOutput {
    Native(u64),
    Extended(u64),
}

impl StatOutput {
    fn address(self) -> u64 {
        match self {
            Self::Native(addr) | Self::Extended(addr) => addr,
        }
    }

    /// To a caller in user namespace `own`.
    fn write(self, stat: &Stat, own: &crate::process::user_ns::UserNs) -> SyscallResult {
        use super::userptr::copy_to_user;
        ufs_status(match self {
            Self::Native(addr) => copy_to_user(addr as *mut Stat<u32, u32>, &stat.shown(own)),
            Self::Extended(addr) => copy_to_user(addr as *mut statx::Statx, &statx::Statx::to(stat, own)),
        })
    }
}

pub fn sys_statx(dirfd: i32, path: u64, flags: u32, mask: u32, buf: u64) -> SyscallResult {
    const SYNC_TYPE: u32 = 0x6000;
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT | AT_EMPTY_PATH | SYNC_TYPE) != 0
        || flags & SYNC_TYPE == SYNC_TYPE || mask & 0x8000_0000 != 0
    {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    stat_at(dirfd, path, flags, StatOutput::Extended(buf))
}

const AT_EMPTY_PATH: u32 = 0x1000;
/// Nothing is mounted on demand here, so this flag changes nothing.
const AT_NO_AUTOMOUNT: u32 = 0x800;

/// newfstatat(dirfd, pathname, statbuf, flags) - Get file status by path
///
/// Linux syscall 262. Supports AT_FDCWD (-100) as dirfd to stat relative
/// to the current working directory. Required by musl libc. Another flag than
/// fstatat(2) lists is EINVAL.
pub fn sys_newfstatat(dirfd: i32, pathname: u64, statbuf: u64, flags: u32) -> SyscallResult {
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT | AT_EMPTY_PATH) != 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    stat_at(dirfd, pathname, flags, StatOutput::Native(statbuf))
}

fn stat_at(dirfd: i32, pathname: u64, flags: u32, out: StatOutput) -> SyscallResult {
    use super::errno::{EFAULT, ENOENT};
    use super::metadata::StatTarget;
    use super::userptr::copy_path_inline_from_user;
    use crate::fs::namei::Target;

    #[cfg(feature = "profile")]
    let mut measurement = stat_measurement::StatMeasurement::start();

    let allow_empty = flags & AT_EMPTY_PATH != 0;
    if out.address() == 0 || (pathname == 0 && !allow_empty) {
        return SyscallResult::Err(EFAULT as u64);
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    crate::profile::stat_mark(0);

    let mut inline = [0; super::user_path::RUN];
    let copied;
    let mut path: &[u8] = if pathname == 0 {
        b""
    } else {
        copied = match copy_path_inline_from_user(pathname, &mut inline) {
            Ok(s) => s,
            Err(e) => return SyscallResult::Err(e as u64),
        };
        &copied
    };
    if path.is_empty() && allow_empty {
        if dirfd != AT_FDCWD {
            return fstat_into(dirfd, out);
        }
        path = b".";
    }
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    crate::profile::stat_mark(1);

    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    crate::profile::stat_mark(2);
    let mut room = core::mem::MaybeUninit::uninit();
    let resolved = match super::metadata::resolve_stat_at(
        dirfd,
        path,
        flags & AT_SYMLINK_NOFOLLOW == 0,
        &cred,
        &mut room,
    ) {
        Ok(StatTarget::Cached(device, attrs)) => {
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            crate::profile::stat_mark(3);
            #[cfg(feature = "profile")]
            measurement.cache_only();
            let result = copy_native_stat(out, device, attrs, &cred.user_ns);
            #[cfg(all(target_arch = "aarch64", feature = "profile"))]
            crate::profile::stat_mark(4);
            return result;
        }
        Ok(StatTarget::Walked(resolved)) => resolved,
        Err(errno) => return SyscallResult::Err(errno),
    };

    match resolved.target {
        Target::Inode { .. } => {}
        Target::Absent { .. } => return SyscallResult::Err(ENOENT as u64),
        Target::User { .. } | Target::Virtual => return match stat_served(&resolved) {
            Ok(stat) => out.write(&stat, &cred.user_ns),
            Err(e) => SyscallResult::Err(e),
        },
    }
    let Some((device, attrs)) = resolved.terminal_attrs else {
        return SyscallResult::Err(super::errno::EIO as u64);
    };
    copy_native_stat(out, device, &attrs, &cred.user_ns)
}

/// The metadata of a file that a program serves, or that is generated.
pub(super) fn stat_served(resolved: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>) -> Result<Stat, u64> {
    if let crate::fs::namei::Target::User { mount, node, .. } = resolved.target {
        let mut stat = Stat::zeroed();
        fill_user_stat(mount, crate::fs::ufs::path::getattr(mount, node)?, &mut stat)?;
        return Ok(stat);
    }
    match &resolved.held {
        Some(held) => descriptor_stat(StatSource::Snapshot(held)),
        None => virtual_node::stat(resolved.virtual_path().unwrap_or("")),
    }
}

fn copy_native_stat(
    out: StatOutput, device: usize, attrs: &crate::fs::vfs::NodeAttrs, own: &crate::process::user_ns::UserNs,
) -> SyscallResult {
    let (user, group) = (attrs.attrs.uid, attrs.attrs.gid);
    match out {
        // Made as the caller reads it, and not copied to be translated.
        StatOutput::Native(addr) => {
            let stat = node_stat(attrs, device, own.uid(user), own.gid(group));
            ufs_status(super::userptr::copy_to_user(addr as *mut Stat<u32, u32>, &stat))
        }
        StatOutput::Extended(_) => out.write(&node_stat(attrs, device, user, group), own),
    }
}

/// `fill_node_stat` of a new one.
#[inline(always)]
fn node_stat<U: Copy, G: Copy>(attrs: &crate::fs::vfs::NodeAttrs, device: usize, user: U, group: G) -> Stat<U, G> {
    let mut stat = Stat::of(user, group);
    stat.st_blksize = 4096;
    fill_node_stat(&mut stat, attrs, device, (user, group));
    stat
}

// =============================================================================
// *at syscall variants (Linux ARM64 uses these instead of legacy syscalls)
// =============================================================================
//
// ARM64 Linux has no open, mkdir, rmdir, link, unlink, symlink, readlink,
// mknod, rename, access. Instead it has *at variants that take a dirfd.
// These wrappers validate AT_FDCWD and delegate to the existing implementations.

/// AT_FDCWD: Use current working directory for relative paths
const AT_FDCWD: i32 = -100;
/// AT_REMOVEDIR flag for unlinkat (behave like rmdir)
const AT_REMOVEDIR: i32 = 0x200;

/// openat(dirfd, pathname, flags, mode) - replacement for open
pub fn sys_openat(dirfd: i32, pathname: u64, flags: u32, mode: u32) -> SyscallResult {
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    let mut lap = crate::profile::Lap::start();
    let result = sys_open_from(dirfd, pathname, flags, mode, 0);
    #[cfg(all(target_arch = "aarch64", feature = "profile"))]
    if flags & O_DIRECTORY != 0 && flags & O_CREAT == 0 {
        lap.lap(crate::profile::WORK_OPEN_DIRECTORY);
    }
    result
}

/// faccessat(dirfd, pathname, mode, flags) - replacement for access
pub fn sys_faccessat(dirfd: i32, pathname: u64, mode: u32, flags: u32) -> SyscallResult {
    const AT_EACCESS: u32 = 0x200;
    if mode & !7 != 0 || flags & !(AT_SYMLINK_NOFOLLOW | AT_EACCESS) != 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    let path = match super::userptr::copy_path_bytes_from_user(pathname) {
        Ok(path) => path,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let cred = match FileCredentials::current(flags & AT_EACCESS == 0) {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let resolved =
        match super::metadata::resolve_attrs_at(dirfd, &path, flags & AT_SYMLINK_NOFOLLOW == 0, &cred) {
            Ok(r) => r,
            Err(errno) => return SyscallResult::Err(errno),
        };
    access_resolved(&resolved, mode, &cred)
}

/// mkdirat(dirfd, pathname, mode) - replacement for mkdir
pub fn sys_mkdirat(dirfd: i32, pathname: u64, mode: u32) -> SyscallResult {
    sys_mkdir_from(dirfd, pathname, mode)
}

/// mknodat(dirfd, pathname, mode, dev) - replacement for mknod
pub fn sys_mknodat(dirfd: i32, pathname: u64, mode: u32, dev: u64) -> SyscallResult {
    super::fifo::sys_mknodat(dirfd, pathname, mode, dev)
}

/// unlinkat(dirfd, pathname, flags) - replacement for unlink and rmdir
///
/// If flags contains AT_REMOVEDIR, behaves like rmdir.
/// Otherwise behaves like unlink.
pub fn sys_unlinkat(dirfd: i32, pathname: u64, flags: i32) -> SyscallResult {
    if flags & !AT_REMOVEDIR != 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    if flags & AT_REMOVEDIR != 0 {
        sys_rmdir_from(dirfd, pathname)
    } else {
        sys_unlink_from(dirfd, pathname)
    }
}

/// symlinkat(target, newdirfd, linkpath) - replacement for symlink
pub fn sys_symlinkat(target: u64, newdirfd: i32, linkpath: u64) -> SyscallResult {
    sys_symlink_from(target, newdirfd, linkpath)
}

/// linkat(olddirfd, oldpath, newdirfd, newpath, flags) - replacement for link
pub fn sys_linkat(
    olddirfd: i32,
    oldpath: u64,
    newdirfd: i32,
    newpath: u64,
    flags: i32,
) -> SyscallResult {
    if flags == 0x1000 {
        let old = match super::userptr::copy_path_bytes_from_user(oldpath) {
            Ok(s) => s,
            Err(e) => return SyscallResult::Err(e),
        };
        if old.is_empty() {
            let new = match resolve_user_create_at(newdirfd, newpath) {
                Ok(r) => r,
                Err(e) => return e,
            };
            if new.target == crate::fs::namei::Target::Virtual {
                if let Err(errno) = new.may_change() {
                    return SyscallResult::Err(errno);
                }
            }
            if let Some(result) = crate::ipc::shmem::link_fd(olddirfd, new.virtual_path().unwrap_or("")) {
                return result;
            }
        }
    }
    sys_link_from(olddirfd, oldpath, newdirfd, newpath)
}

/// renameat(olddirfd, oldpath, newdirfd, newpath) - replacement for rename
pub fn sys_renameat(olddirfd: i32, oldpath: u64, newdirfd: i32, newpath: u64) -> SyscallResult {
    sys_rename_from(olddirfd, oldpath, newdirfd, newpath, RenameMode::Replace)
}

/// The SFTP v3 rename operation must fail when a destination already exists.
/// Carry RENAME_NOREPLACE to the filesystem's locked namespace transaction.
pub fn sys_renameat2(olddirfd: i32, oldpath: u64, newdirfd: i32, newpath: u64, flags: u32) -> SyscallResult {
    let mode = match flags {
        0 => RenameMode::Replace,
        1 => RenameMode::NoReplace,
        // RENAME_EXCHANGE (the rust-lang libc crate's linux binding); with
        // RENAME_NOREPLACE it is EINVAL (renameat2(2)).
        2 => RenameMode::Exchange,
        _ => return SyscallResult::Err(super::errno::EINVAL as u64),
    };
    sys_rename_from(olddirfd, oldpath, newdirfd, newpath, mode)
}

/// readlinkat(dirfd, pathname, buf, bufsiz) - replacement for readlink
pub fn sys_readlinkat(dirfd: i32, pathname: u64, buf: u64, bufsiz: u64) -> SyscallResult {
    sys_readlink_from(dirfd, pathname, buf, bufsiz)
}

// =============================================================================
// utimensat - Update file timestamps
// =============================================================================

/// Special timespec value: set timestamp to current time
const UTIME_NOW: i64 = 0x3FFFFFFF;
/// Special timespec value: leave timestamp unchanged
const UTIME_OMIT: i64 = 0x3FFFFFFE;
/// AT_SYMLINK_NOFOLLOW flag
const AT_SYMLINK_NOFOLLOW: u32 = 0x100;

/// Timespec layout for utimensat (matches Linux ABI)
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct UtimeTimespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

/// utimensat(dirfd, pathname, times, flags) - Update file timestamps
///
/// If pathname is NULL and dirfd is a valid fd: operate on that fd (futimens behavior).
/// If it is empty, with AT_EMPTY_PATH: on what dirfd holds, also through O_PATH.
/// If times is NULL: set atime and mtime to current time.
/// Otherwise: read two Timespec structs from userspace for atime and mtime.
/// UTIME_NOW (0x3FFFFFFF): use current time for that field.
/// UTIME_OMIT (0x3FFFFFFE): don't change that timestamp.
pub fn sys_utimensat(dirfd: i32, path_ptr: u64, times_ptr: u64, flags: u32) -> SyscallResult {
    // Linux refuses AT_EMPTY_PATH without a path.
    let empty = flags & super::metadata::AT_EMPTY_PATH != 0;
    if flags & !(AT_SYMLINK_NOFOLLOW | super::metadata::AT_EMPTY_PATH) != 0 || empty && path_ptr == 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    let times = match times_ptr {
        0 => Ok(None),
        address => super::userptr::copy_from_user(address as *const [UtimeTimespec; 2]).map(Some),
    };
    match times {
        Ok(times) => set_times(dirfd, path_ptr, times, flags),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// `sys_utimensat` with its times read, for the older calls that have them in
/// other forms (`older`). None sets both to the current time.
pub(super) fn set_times(dirfd: i32, path_ptr: u64, times: Option<[UtimeTimespec; 2]>, flags: u32) -> SyscallResult {
    use crate::fs::vfs::{Timestamp, attributes::TimesAccess};
    let empty = flags & super::metadata::AT_EMPTY_PATH != 0;
    let (sec, nsec) = crate::time::get_real_time_ns();
    let current = Timestamp { sec, nsec: nsec as u32 };
    // Who may change the times (POSIX utimensat): setting both to the current
    // time needs ownership, write permission or privilege; any other change
    // needs ownership or privilege.
    let mut access = TimesAccess::OwnerOrWrite;

    // Determine what atime/mtime to set
    let (set_atime, set_mtime) = if let Some(times) = times {
        // Each tv_nsec is UTIME_NOW, UTIME_OMIT, or a nanosecond count in
        // [0, 999999999]; anything else is EINVAL, checked for both before
        // either is acted on (POSIX utimensat).
        let valid = |nsec: i64| {
            nsec == UTIME_NOW || nsec == UTIME_OMIT || (0..1_000_000_000).contains(&nsec)
        };
        if !valid(times[0].tv_nsec) || !valid(times[1].tv_nsec) {
            return SyscallResult::Err(super::errno::EINVAL as u64);
        }
        if times.iter().any(|t| t.tv_nsec != UTIME_NOW) {
            access = TimesAccess::Owner;
        }

        let atime = if times[0].tv_nsec == UTIME_NOW {
            Some(current)
        } else if times[0].tv_nsec == UTIME_OMIT {
            None
        } else {
            Some(Timestamp { sec: times[0].tv_sec, nsec: times[0].tv_nsec as u32 })
        };

        let mtime = if times[1].tv_nsec == UTIME_NOW {
            Some(current)
        } else if times[1].tv_nsec == UTIME_OMIT {
            None
        } else {
            Some(Timestamp { sec: times[1].tv_sec, nsec: times[1].tv_nsec as u32 })
        };

        (atime, mtime)
    } else {
        (Some(current), Some(current))
    };

    // Encode the same resolved timestamps for the unsigned nanosecond daemon ABI.
    let ns = |t: Timestamp| {
        u64::try_from(t.sec).ok().and_then(|sec| sec.checked_mul(1_000_000_000))
            .and_then(|v| v.checked_add(u64::from(t.nsec))).ok_or(super::errno::EOVERFLOW as u64)
    };
    let user_times = set_atime.map(ns).transpose().and_then(|atime_ns| {
        set_mtime.map(ns).transpose().map(|mtime_ns| ufs_abi::payload::SetTimes { atime_ns, mtime_ns })
    });

    // What inotify(7) calls it.
    let event = match (set_atime, set_mtime) {
        // If both are OMIT, nothing to do
        (None, None) => return SyscallResult::Ok(0),
        (Some(_), None) => IN_ACCESS,
        (None, Some(_)) => IN_MODIFY,
        (Some(_), Some(_)) => IN_ATTRIB,
    };
    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let in_memory = |object: &crate::ipc::shmem::ShmObject| {
        object.set_times(set_atime, set_mtime, &cred, access).map_or_else(SyscallResult::Err, |()| SyscallResult::Ok(0))
    };
    let in_dev = |node: &super::metadata::DevNode| {
        node.set_times(set_atime, set_mtime, &cred, access).map_or_else(SyscallResult::Err, |()| SyscallResult::Ok(0))
    };
    let by_descriptor = |entry: Result<crate::ipc::fd::FileDescriptor, u64>| {
        use super::metadata::Timed;
        let entry = match entry {
            Ok(entry) => entry,
            Err(errno) => return SyscallResult::Err(errno),
        };
        let result = match super::metadata::timed(&entry) {
            Ok(Timed::Memory(object)) => in_memory(object),
            Ok(Timed::Node(node)) => in_dev(&node),
            Ok(Timed::Inode((fs, node))) => update_inode_timestamps(fs.as_ref(), node.ino, set_atime, set_mtime, &cred, access),
            Err(errno) => return SyscallResult::Err(errno),
        };
        notify::after(&entry, result, event)
    };

    // Determine the target inode
    if path_ptr == 0 {
        // futimens behavior: operate on dirfd
        return by_descriptor(super::metadata::io_entry(dirfd));
    }

    // Path-based: resolve path
    let path = match super::userptr::copy_path_bytes_from_user(path_ptr) {
        Ok(s) => s,
        Err(e) => return SyscallResult::Err(e as u64),
    };

    if path.is_empty() {
        if !empty {
            return SyscallResult::Err(super::errno::ENOENT as u64);
        }
        if dirfd != AT_FDCWD {
            return by_descriptor(super::metadata::descriptor_entry(dirfd));
        }
        return match super::metadata::cwd_inode(&cred) {
            Ok(((fs, node), _on)) => update_inode_timestamps(fs.as_ref(), node.ino, set_atime, set_mtime, &cred, access),
            Err(errno) => SyscallResult::Err(errno),
        };
    }

    let no_follow = (flags & AT_SYMLINK_NOFOLLOW) != 0;
    let resolved = match super::metadata::resolve_at(dirfd, &path, !no_follow, &cred) {
        Ok(resolved) => resolved,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // proc_pid_fd(5): the link leads to the open object itself.
    if let (crate::fs::namei::Target::Virtual, Some(held)) = (resolved.target, resolved.held.as_ref()) {
        return by_descriptor(held.try_snapshot().map_err(|errno| errno as u64));
    }
    if resolved.is_absent() {
        return SyscallResult::Err(super::errno::ENOENT as u64);
    }
    if let Err(errno) = resolved.may_change() {
        return SyscallResult::Err(errno);
    }
    if let crate::fs::namei::Target::User { mount, node, .. } = resolved.target {
        let times = match user_times { Ok(times) => times, Err(e) => return SyscallResult::Err(e) };
        let result = ufs_status(crate::fs::ufs::path::utimens(mount, node, times, access == TimesAccess::Owner, &cred));
        return tell_at(result, &resolved, event);
    }
    if let Some(object) = super::metadata::shared_memory(&resolved) {
        return tell_at(in_memory(&object), &resolved, event);
    }
    if let Some(node) = super::metadata::DevNode::at(&resolved) {
        return tell_at(in_dev(&node), &resolved, event);
    }
    if resolved.mount().is_none() {
        let errno = if resolved.is_absent() { super::errno::ENOENT } else { super::errno::EOPNOTSUPP };
        return SyscallResult::Err(errno as u64);
    }
    match crate::fs::vfs::names::target(&resolved) {
        Ok((fs, node)) => {
            let result = update_inode_timestamps(fs.as_ref(), node.ino, set_atime, set_mtime, &cred, access);
            tell_at(result, &resolved, event)
        }
        Err(error) => SyscallResult::Err(error.into()),
    }
}

fn update_inode_timestamps(
    fs: &dyn crate::fs::vfs::FileSystem,
    ino: u64,
    set_atime: Option<crate::fs::vfs::Timestamp>,
    set_mtime: Option<crate::fs::vfs::Timestamp>,
    cred: &FileCredentials,
    access: crate::fs::vfs::attributes::TimesAccess,
) -> SyscallResult {
    use crate::fs::vfs::attributes::timestamp_change_acl;
    // Bound namespace contention so the syscall returns to signal delivery.
    for _ in 0..16 {
        let attrs = match fs.getattr(ino) {
            Ok(attrs) => attrs,
            Err(error) => return SyscallResult::Err(error.into()),
        };
        // utimensat(2): an immutable file keeps its times, and an append-only
        // one takes only the current time for both.
        let now = matches!(access, crate::fs::vfs::attributes::TimesAccess::OwnerOrWrite);
        if let Err(errno) = crate::fs::attrs::inode_flags::may_set_times(attrs.flags, now) {
            return SyscallResult::Err(errno as u64);
        }
        let attrs = attrs.attrs;
        let acl = crate::fs::vfs::acl::access(fs, ino, attrs, cred);
        let request = match timestamp_change_acl(attrs, acl.as_ref(), set_atime, set_mtime, cred, access) {
            Ok(request) => request,
            Err(error) => return SyscallResult::Err(error.into()),
        };
        match fs.setattr(ino, request) {
            Err(error) if error.0 == super::errno::EAGAIN => continue,
            Ok(()) => return SyscallResult::Ok(0),
            Err(error) => return SyscallResult::Err(error.into()),
        }
    }
    SyscallResult::Err(super::errno::EAGAIN as u64)
}

/// Flush the open inode's data and metadata through its filesystem.
pub fn sys_fsync(fd: i32) -> SyscallResult {
    let entry = match super::metadata::io_entry(fd) {
        Ok(entry) => entry,
        Err(errno) => return SyscallResult::Err(errno),
    };
    if let FdKind::Ipc(object) = &entry.kind {
        if let Some(file) = object.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>() {
            return match file.sync() {
                Ok(()) => SyscallResult::Ok(0),
                Err(errno) => SyscallResult::Err(errno),
            };
        }
        return match object.sync() {
            Ok(()) => SyscallResult::Ok(0),
            Err(errno) => SyscallResult::Err(errno),
        };
    }
    // Through the description, which reports a failed writeback of the
    // file once (docs/plans/e3-page-cache.md 11.6).
    let result = match &entry.kind {
        FdKind::RegularFile(file) => {
            crate::fs::vfs::mount::heard(file.open.node.mount, &*file.open.fs, file.open.fsync(false))
        }
        FdKind::Directory(dir) => {
            let (fs, node) = {
                let dir = dir.lock();
                (dir.open.fs.clone(), dir.open.node.clone())
            };
            crate::fs::vfs::mount::heard(node.mount, &*fs, fs.fsync(&node, false))
        }
        _ => return SyscallResult::Err(super::errno::EINVAL as u64),
    };
    match result {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno.into()),
    }
}

/// What statfs(2) calls DEVFS_SUPER_MAGIC.
pub(crate) const DEVFS_MAGIC: u64 = 0x1373;

/// Linux 64-bit statfs ABI: fifteen 64-bit words on x86-64 and ARM64,
/// including fsid and four reserved words.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Statfs {
    kind: u64,
    bsize: u64,
    blocks: u64,
    bfree: u64,
    bavail: u64,
    files: u64,
    ffree: u64,
    fsid: [i32; 2],
    namelen: u64,
    frsize: u64,
    flags: u64,
    spare: [u64; 4],
}

fn filesystem_statfs(
    mount: usize,
    fs: &dyn crate::fs::vfs::FileSystem,
    flags: crate::fs::attrs::MountFlags,
) -> Result<Statfs, u64> {
    let stats = fs.statfs().map_err(u64::from)?;
    mounted_statfs(mount, Statfs {
        kind: stats.magic,
        bsize: stats.block_size,
        blocks: stats.blocks,
        bfree: stats.free_blocks,
        bavail: stats.available_blocks,
        files: stats.inodes,
        ffree: stats.free_inodes,
        fsid: [0; 2],
        namelen: stats.max_name_len,
        frsize: stats.block_size,
        flags: 0x20 | stats.flags.statvfs_bits() | flags.statvfs_bits(),
        spare: [0; 4],
    })
}

fn mounted_statfs(mount: usize, mut stat: Statfs) -> Result<Statfs, u64> {
    stat.fsid = crate::fs::vfs::mount::fsid(mount).ok_or(super::errno::ENOENT as u64)?;
    Ok(stat)
}

fn mounted_virtual_statfs(path: &str, kind: u64) -> Result<Statfs, u64> {
    let mount = crate::fs::vfs::mount::find_mount(path).ok_or(super::errno::ENOENT as u64)?;
    mounted_statfs(mount, virtual_statfs(kind))
}

/// Virtual filesystems report 0 for block/inode capacity and free counts.
fn virtual_statfs(kind: u64) -> Statfs {
    Statfs {
        kind,
        bsize: 4096,
        frsize: 4096,
        namelen: 255,
        flags: 0x20,
        ..Statfs::default()
    }
}

fn resolved_statfs(resolved: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>) -> Result<Statfs, u64> {
    use crate::fs::namei::Target;
    match resolved.target {
        Target::User { mount, node, .. } => user_statfs(mount, node),
        // The mount's options join the filesystem's own read-only flag.
        Target::Inode { mount, .. } => {
            let fs = crate::fs::vfs::mount::filesystem(mount.0).map_err(u64::from)?;
            let flags = crate::fs::vfs::mount::flags_on(mount.0).ok_or(super::errno::ENOENT as u64)?;
            filesystem_statfs(mount.0, fs.as_ref(), flags)
        },
        Target::Absent { .. } => Err(super::errno::ENOENT as u64),
        Target::Virtual if resolved.virtual_absent => Err(super::errno::ENOENT as u64),
        Target::Virtual => {
            let mut stat = mounted_virtual_statfs(
                core::str::from_utf8(&resolved.name).map_err(|_| super::errno::ENOENT as u64)?,
                virtual_magic(&resolved.name),
            )?;
            let on = resolved.virtual_mount.and_then(crate::fs::vfs::mount::flags_on).unwrap_or_default();
            stat.flags |= on.statvfs_bits();
            Ok(stat)
        }
    }
}

fn virtual_magic(path: &[u8]) -> u64 {
    if path == b"/proc" || path.starts_with(b"/proc/") {
        0x9fa0
    } else if path == b"/sys" || path.starts_with(b"/sys/") {
        // statfs(2) SYSFS_MAGIC, as `procfs::sysfs::SYSFS_MAGIC`.
        0x6265_6572
    } else if path == b"/dev/pts" || path.starts_with(b"/dev/pts/") {
        0x1cd1
    } else if path == b"/dev/mqueue" || path.starts_with(b"/dev/mqueue/") {
        0x19800202
    } else if path == b"/dev/shm" || path.starts_with(b"/dev/shm/") {
        0x01021994
    } else {
        0x1373
    }
}

/// The free blocks and inodes, as statfs(2) gives them, of the filesystem whose
/// files have this `st_dev`, if mount namespace `space` shows it (ustat(2)).
#[cfg(any(test, target_arch = "x86_64"))]
pub(super) fn free_on_device(space: usize, device: u64) -> Result<(u64, u64), u64> {
    use crate::fs::vfs::mount::{self, Entered};
    let stat = match mount::of_device(space, device).ok_or(super::errno::EINVAL as u64)? {
        Entered::Fs(mount, _) => {
            filesystem_statfs(mount, mount::filesystem(mount)?.as_ref(), crate::fs::attrs::MountFlags::default())?
        }
        Entered::User(mount, node) => user_statfs(mount, node)?,
        Entered::Virtual(..) | Entered::Object(_) | Entered::Ending(_) => Statfs::default(),
    };
    Ok((stat.bfree, stat.ffree))
}

pub fn sys_statfs(pathname: u64, buf: u64) -> SyscallResult {
    // statvfs follows the final symlink, including cross-mount links, and
    // resolves physical .. components through the shared namei walk.
    let resolved = match resolve_user(pathname, true) {
        Ok(r) => r,
        Err(e) => return e,
    };
    // A link in /proc/<pid>/ns names an nsfs file, which is on no mount.
    let namespace = resolved.held.as_ref().is_some_and(|held| NamespaceFile::of(&held.kind).is_some());
    let stat = if namespace { Ok(virtual_statfs(NSFS_MAGIC)) } else { resolved_statfs(&resolved) };
    let stat = match stat {
        Ok(s) => s,
        Err(e) => return SyscallResult::Err(e),
    };
    match super::userptr::copy_to_user(buf as *mut Statfs, &stat) {
        Ok(()) => SyscallResult::Ok(0),
        Err(e) => SyscallResult::Err(e),
    }
}

pub fn sys_fstatfs(fd: i32, buf: u64) -> SyscallResult {
    // Validate and snapshot before filesystem I/O, even for a non-file fd.
    let (native, kind, mount_flags) = {
        let tid = match crate::task::scheduler::current_thread_id() {
            Some(t) => t,
            None => return SyscallResult::Err(9),
        };
        let guard = crate::process::manager();
        let entry = guard
            .as_ref()
            .and_then(|m| m.find_process_by_thread(tid))
            .and_then(|(_, p)| p.fd_table.get(fd))
            .map(|e| PathOnly::held(&e.kind).unwrap_or(e));
        match entry {
            Some(e) => match e.kind.try_snapshot() {
                Ok(kind) => (e.namespace_node.clone(), kind, e.mount_flags()),
                Err(error) => return SyscallResult::Err(error as u64),
            },
            None => return SyscallResult::Err(9),
        }
    };
    // Descriptor options retain the selected bind mount even after rename.
    let stat = if let Some(handle) = native {
        crate::fs::vfs::names::held(&handle).map_err(u64::from)
            .and_then(|(fs, _node)| filesystem_statfs(handle.mount, fs.as_ref(), mount_flags))
    } else {
        match kind {
            FdKind::Ipc(object) => {
                if let Some(file) = object.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>() {
                    user_statfs(file.mount, file.node)
                } else if let Some(file) = object.as_any().downcast_ref::<PathFile>() {
                    mounted_virtual_statfs(&file.path, virtual_magic(file.path.as_bytes()))
                } else if object.statfs_magic() == NSFS_MAGIC {
                    Ok(virtual_statfs(NSFS_MAGIC))
                } else {
                    let kind = object.statfs_magic();
                    let path = match kind {
                        0x19800202 => "/dev/mqueue",
                        DEVFS_MAGIC => "/dev",
                        _ => "/dev/shm",
                    };
                    mounted_virtual_statfs(path, kind)
                }
            },
            FdKind::RegularFile(file) => {
                filesystem_statfs(file.open.node.mount, file.open.fs.as_ref(), mount_flags)
            }
            FdKind::Directory(dir) => {
                let (mount, fs) = {
                    let dir = dir.lock();
                    (dir.namespace_mount, dir.open.fs.clone())
                };
                filesystem_statfs(mount, fs.as_ref(), mount_flags)
            }
            FdKind::FifoRead(_, _, entry)
            | FdKind::FifoWrite(_, _, entry)
            | FdKind::FifoReadWrite(_, _, entry) => {
                let handle = entry.lock().handle.clone();
                handle.as_ref().ok_or(5u64)
                    .and_then(|handle| crate::fs::vfs::names::held(handle).map_err(u64::from))
                    .and_then(|(fs, node)| filesystem_statfs(node.mount, fs.as_ref(), mount_flags))
            }
            FdKind::ProcfsFile(file) if matches!(file.source, crate::fs::procfs::ProcEntryType::Sysfs(_)) => {
                mounted_virtual_statfs("/sys", crate::fs::procfs::sysfs::SYSFS_MAGIC)
            }
            FdKind::ProcfsDirectory { ref path, .. } if crate::fs::procfs::sysfs::contains(path) => {
                mounted_virtual_statfs("/sys", crate::fs::procfs::sysfs::SYSFS_MAGIC)
            }
            FdKind::ProcfsFile(_) | FdKind::ProcfsDirectory { .. } => {
                mounted_virtual_statfs("/proc", 0x9fa0)
            }
            FdKind::PipeRead(_) | FdKind::PipeWrite(_) => Ok(virtual_statfs(0x50495045)),
            FdKind::Device(_) | FdKind::StdIo(_) | FdKind::DevfsDirectory => {
                mounted_virtual_statfs("/dev", DEVFS_MAGIC)
            }
            FdKind::DevptsDirectory | FdKind::PtyMaster(_) | FdKind::PtySlave(_) => {
                mounted_virtual_statfs("/dev/pts", 0x1cd1)
            }
            FdKind::Epoll(_) => Ok(virtual_statfs(0x09041934)),
            FdKind::Socket(_) => Ok(virtual_statfs(0x534f434b)),
        }
    };
    let stat = stat.map(|stat| Statfs { flags: stat.flags | mount_flags.statvfs_bits(), ..stat });
    match stat.and_then(|s| super::userptr::copy_to_user(buf as *mut Statfs, &s)) {
        Ok(()) => SyscallResult::Ok(0),
        Err(e) => SyscallResult::Err(e),
    }
}

/// Write back dirty shared mappings and flush mounted devices. sync(2) is
/// always successful, so an error goes to the console, and the other mounts
/// are synced all the same; fsync reports a file's own errors.
pub fn sys_sync() -> SyscallResult {
    let _ = crate::fs::vfs::mount::each_filesystem(|one| {
        if let Err(error) = one.fs.sync() {
            log::error!("sync: {}: not written in full (errno {})", one.name(), error.0);
        }
        Ok::<(), crate::fs::errno::Errno>(())
    });
    SyscallResult::Ok(0)
}

/// syncfs(2): what sync does for the filesystem that holds the open file, and
/// the caller gets its error. A filesystem served by a process has a request
/// for one file only, so there it is that file's fsync. A pipe, a socket, and
/// a file of a virtual filesystem have nothing to write.
pub fn sys_syncfs(fd: i32) -> SyscallResult {
    let entry = match super::metadata::io_entry(fd) {
        Ok(entry) => entry,
        Err(errno) => return SyscallResult::Err(errno),
    };
    if let FdKind::Ipc(object) = &entry.kind {
        // By the file, not by `fd` again: another thread can close that number
        // and open another file at it meanwhile.
        if let Some(file) = object.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>() {
            return match file.sync() {
                Ok(()) => SyscallResult::Ok(0),
                Err(errno) => SyscallResult::Err(errno),
            };
        }
    }
    let sync = |(storage, fs): (usize, alloc::sync::Arc<dyn crate::fs::vfs::FileSystem>)| {
        crate::fs::vfs::mount::heard(storage, &*fs, fs.sync())
    };
    match held_filesystem(&entry).map_or(Ok(()), sync) {
        Ok(()) => SyscallResult::Ok(0),
        Err(error) => SyscallResult::Err(error.into()),
    }
}

/// sync_file_range(2). The written-back pages go to the disk in the background anyway, so
/// SYNC_FILE_RANGE_WRITE alone has nothing to add. With a flag that waits, the whole
/// file's data goes to the disk before the call returns.
pub fn sys_sync_file_range(fd: i32, offset: i64, count: i64, flags: u32) -> SyscallResult {
    const WAIT_BEFORE: u32 = 1;
    const WRITE: u32 = 2;
    const WAIT_AFTER: u32 = 4;
    let sync = || {
        let entry = super::metadata::io_entry(fd)?;
        if flags & !(WAIT_BEFORE | WRITE | WAIT_AFTER) != 0
            || offset < 0
            || count < 0
            || offset.checked_add(count).is_none()
        {
            return Err(super::errno::EINVAL as u64);
        }
        let waits = flags & (WAIT_BEFORE | WAIT_AFTER) != 0;
        match &entry.kind {
            FdKind::RegularFile(file) if waits => {
                file.open.fs.fsync(&file.open.node, true).map_err(u64::from)
            }
            FdKind::RegularFile(_) | FdKind::Directory(_) => Ok(()),
            FdKind::Ipc(object) => match object.as_any().downcast_ref::<crate::fs::ufs::file::UfsFile>() {
                Some(file) if waits => file.sync(),
                Some(_) => Ok(()),
                None => match object.as_any().downcast_ref::<crate::fs::devfs::disk_file::DiskFile>() {
                    Some(_) if waits => object.sync(),
                    Some(_) => Ok(()),
                    None if object.goes_on() => Ok(()),
                    None => Err(super::errno::ESPIPE as u64),
                },
            },
            _ => Err(super::errno::ESPIPE as u64),
        }
    };
    match sync() {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// The filesystem that holds the open file, and the `VNode::mount` of its files: a
/// FIFO's and a device's by its name on a volume too. A socket, a pipe, and what is in /proc or /dev have none.
pub(super) fn held_filesystem(
    entry: &crate::ipc::fd::FileDescriptor,
) -> Option<(usize, alloc::sync::Arc<dyn crate::fs::vfs::FileSystem>)> {
    let of = |node: &crate::fs::vfs::VNode| (node.mount, node.filesystem.clone());
    match &entry.kind {
        FdKind::RegularFile(file) => Some((file.open.node.mount, file.open.fs.clone())),
        FdKind::Directory(dir) => {
            let dir = dir.lock();
            Some((dir.open.node.mount, dir.open.fs.clone()))
        }
        FdKind::FifoRead(_, _, fifo) | FdKind::FifoWrite(_, _, fifo) | FdKind::FifoReadWrite(_, _, fifo) => {
            crate::arch_without_interrupts(|| fifo.lock().handle.clone()).map(|node| of(&node))
        }
        _ => entry.namespace_node.as_ref().map(|node| of(node)),
    }
}

fn is_pipe(kind: &FdKind) -> bool {
    matches!(kind, FdKind::PipeRead(_) | FdKind::PipeWrite(_)
        | FdKind::FifoRead(..) | FdKind::FifoWrite(..) | FdKind::FifoReadWrite(..))
}

/// Accept POSIX file access hints (docs/plans/e3-page-cache.md 8.1).
/// NORMAL, SEQUENTIAL and RANDOM set the description's readahead hint;
/// WILLNEED queues the range to the readahead worker; DONTNEED drops the
/// range's clean pages that no mapping covers, and the clean copies a
/// filesystem keeps below the page cache (ext2's file data in the block
/// cache, `FileSystem::advise_dontneed`). NOREUSE has no effect.
pub fn sys_fadvise(fd: i32, offset: i64, len: i64, advice: i32) -> SyscallResult {
    use super::errno::{EINVAL, ESPIPE};

    if offset < 0 || len < 0 || !(0..=5).contains(&advice) {
        return SyscallResult::Err(EINVAL as u64);
    }
    let entry = match super::metadata::io_entry(fd) {
        Ok(entry) => entry,
        Err(errno) => return SyscallResult::Err(errno),
    };
    if is_pipe(&entry.kind) {
        return SyscallResult::Err(ESPIPE as u64);
    }
    use crate::memory::{file_map, readahead::Hint};
    if let FdKind::RegularFile(file) = &entry.kind {
        let node = &file.open.node;
        const PAGE_SIZE: u64 = 4096;
        let first = offset as u64 / PAGE_SIZE;
        let last = if len == 0 { u64::MAX } else { (offset as u64 + len as u64).div_ceil(PAGE_SIZE) };
        // Advice is a hint: it does not change the outcome of a read or a
        // mapping of this file, so it reports no error past here.
        match advice {
            0 => file.readahead.lock().set_hint(Hint::Normal),
            1 => file.readahead.lock().set_hint(Hint::Random),
            2 => file.readahead.lock().set_hint(Hint::Sequential),
            3 => {
                file_map::advise_willneed(node, first, last - first);
            }
            4 => {
                file_map::advise_dontneed(node, first, last);
                file.open.fs.advise_dontneed(node, offset as u64, len as u64);
            }
            _ => {}
        }
    }
    SyscallResult::Ok(0)
}

/// Reserve storage before reporting success, preserving the open description's offset.
pub fn sys_fallocate(fd: i32, mode: u32, offset: i64, len: i64) -> SyscallResult {
    if offset < 0 || len <= 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    if let Err(errno) = crate::fs::vfs::falloc::validate(mode) {
        return SyscallResult::Err(errno.into());
    }
    match super::metadata::io_entry(fd) {
        Ok(entry) => notify::filled(&entry, allocate(&entry, mode, offset, len)),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn allocate(entry: &crate::ipc::fd::FileDescriptor, mode: u32, offset: i64, len: i64) -> SyscallResult {
    use super::errno::{EBADF, EFBIG, ENODEV, ESPIPE};
    use crate::fs::vfs::falloc;

    if is_pipe(&entry.kind) {
        return SyscallResult::Err(ESPIPE as u64);
    }
    if !entry.writable() {
        return SyscallResult::Err(EBADF as u64);
    }
    if !matches!(entry.kind, FdKind::RegularFile(_) | FdKind::Ipc(_)) {
        return SyscallResult::Err(ENODEV as u64);
    }
    let Some(end) = offset.checked_add(len) else {
        return SyscallResult::Err(EFBIG as u64);
    };
    if mode & falloc::KEEP_SIZE == 0 && end as u64 > super::resource::current_fsize() {
        super::resource::signal_fsize();
        return SyscallResult::Err(EFBIG as u64);
    }
    let file = match &entry.kind {
        FdKind::RegularFile(file) => file,
        FdKind::Ipc(object) => {
            return match object.allocate(mode, offset as u64, end as u64) {
                Ok(()) => SyscallResult::Ok(0),
                Err(errno) => SyscallResult::Err(errno),
            };
        }
        _ => return SyscallResult::Err(ENODEV as u64),
    };
    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    // fallocate(2): EPERM on an immutable file, and on an append-only one
    // for any change but allocation.
    match file.open.fs.getattr(file.open.node.ino) {
        Ok(attrs) if attrs.flags & crate::fs::attrs::inode_flags::IMMUTABLE != 0
            || (attrs.flags & crate::fs::attrs::inode_flags::APPEND != 0 && mode & !falloc::KEEP_SIZE != 0) => {
            return SyscallResult::Err(super::errno::EPERM as u64);
        }
        Ok(_) => {}
        Err(errno) => return SyscallResult::Err(errno.into()),
    }
    let filled = crate::fs::vfs::capability::end(&file.open.node)
        .and_then(|()| file.open.fs.fallocate(&file.open.node, mode, offset as u64, len as u64, cred.clears_set_id()));
    match filled.and_then(|()| settle_size(&*file.open.fs, &file.open.node)) {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno.into()),
    }
}

/// ftruncate changes the inode, leaving every open file description's offset alone.
pub fn sys_ftruncate(fd: i32, length: i64) -> SyscallResult {
    if length < 0 {
        return SyscallResult::Err(super::errno::EINVAL as u64);
    }
    match super::metadata::io_entry(fd) {
        Ok(entry) => notify::after(&entry, resize(&entry, length), IN_MODIFY),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn resize(entry: &crate::ipc::fd::FileDescriptor, length: i64) -> SyscallResult {
    if let FdKind::Ipc(object) = &entry.kind {
        if !entry.writable() {
            return SyscallResult::Err(super::errno::EINVAL as u64);
        }
        return match object.truncate(length as u64) {
            Ok(()) => SyscallResult::Ok(0),
            Err(errno) => SyscallResult::Err(errno),
        };
    }
    let (fs, node) = match &entry.kind {
        FdKind::RegularFile(file) if entry.writable() => {
            (file.open.fs.clone(), file.open.node.clone())
        }
        _ => return SyscallResult::Err(super::errno::EINVAL as u64),
    };
    let size_limit = super::resource::current_fsize();
    let clear_setid = match current_file_credentials() {
        Ok(cred) => cred.clears_set_id(),
        Err(errno) => return SyscallResult::Err(errno),
    };
    let attrs = match fs.getattr(node.ino) {
        Ok(attrs) => attrs,
        Err(errno) => return SyscallResult::Err(errno.into()),
    };
    let len = length as u64;
    if len > attrs.size && len > size_limit {
        super::resource::signal_fsize();
        return SyscallResult::Err(super::errno::EFBIG as u64);
    }
    let fixed = |attrs: crate::fs::vfs::NodeAttrs| crate::fs::attrs::inode_flags::may_change(attrs.flags).map_err(crate::fs::errno::Errno);
    let resized = fixed(attrs)
        .and_then(|()| crate::fs::vfs::capability::end(&node))
        .and_then(|()| crate::fs::vfs::FileSystem::resize(fs.as_ref(), &node, len, clear_setid, &fixed));
    match resized.and_then(|()| settle_size(&*fs, &node)) {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno.into()),
    }
}

/// truncate resolves the final symlink and resizes the same inode open FDs use.
pub fn sys_truncate(pathname: u64, length: i64) -> SyscallResult {
    use super::errno::{EINVAL, ENOENT};
    use crate::fs::namei::Target;
    if length < 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    let path = match super::userptr::copy_path_bytes_from_user(pathname) {
        Ok(path) => path,
        Err(errno) => return SyscallResult::Err(errno as u64),
    };
    if path.is_empty() {
        return SyscallResult::Err(ENOENT as u64);
    }
    let resolved = match crate::fs::namei::resolve_bytes(&path, true) {
        Ok(r) => r,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let writer;
    match resolved.target {
        Target::User { mount, node, .. } => {
            let cred = match current_file_credentials() { Ok(c) => c, Err(e) => return SyscallResult::Err(e) };
            let result = ufs_status(crate::fs::ufs::path::truncate(mount, node, length as u64, &cred));
            return tell_at(result, &resolved, IN_MODIFY);
        }
        Target::Inode { mount, .. } => {
            // A writer of the mount until the truncation is done.
            writer = match crate::fs::vfs::mount::hold(mount.0, true) {
                Ok(held) if held.writes() => Some(held),
                Ok(_) => return SyscallResult::Err(super::errno::EROFS as u64),
                Err(error) => return SyscallResult::Err(error.into()),
            };
        }
        Target::Absent { .. } => return SyscallResult::Err(ENOENT as u64),
        Target::Virtual if resolved.is_mount_point() && !resolved.is_virtual_file() => {
            return SyscallResult::Err(super::errno::EISDIR as u64)
        }
        Target::Virtual if held_memory(&resolved).is_some() => {
            let cut = resolved.may_change().and_then(|()| current_file_credentials())
                .and_then(|cred| held_memory(&resolved).map_or(Ok(()), |file| file.truncate_by_name(length as u64, &cred)));
            return tell_at(ufs_status(cut), &resolved, IN_MODIFY);
        }
        Target::Virtual => {
            // Resolve virtual paths through their filesystem before rejecting resize.
            let fd = match sys_open(pathname, O_RDONLY, 0) {
                SyscallResult::Ok(fd) => fd as i32,
                error => return error,
            };
            let _ = super::pipe::sys_close(fd);
            return match resolved.may_change() {
                Err(errno) => SyscallResult::Err(errno),
                Ok(()) => SyscallResult::Err(EINVAL as u64),
            };
        }
    };
    let cred = match current_file_credentials() {
        Ok(cred) => cred,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let size_limit = super::resource::current_fsize();
    let (fs, node) = match crate::fs::vfs::names::target(&resolved) {
        Ok(target) => target,
        Err(error) => return SyscallResult::Err(error.into()),
    };
    let length = length as u64;
    // A truncation is write access for its duration: a running image's is
    // refused (ETXTBSY, docs/plans/e3-page-cache.md 10.3), after the
    // permission check a refusal must not hide.
    let attrs = match fs.getattr(node.ino) {
        Ok(attrs) => attrs,
        Err(error) => return SyscallResult::Err(error.into()),
    };
    if let Err(error) = check_node_open_access(&*fs, node.ino, attrs.attrs, O_WRONLY, &cred) {
        return SyscallResult::Err(error);
    }
    // No open has seen the file's attributes for `settle_size`.
    crate::fs::attrs::inode_flags::note(attrs.flags);
    let _writer = match node.map.open_writer() {
        Ok(writer) => writer,
        Err(error) => {
            log::warn!("ETXTBSY: truncation of a running image refused (ino {})", node.ino);
            return SyscallResult::Err(error.into());
        }
    };
    let exceeded = core::cell::Cell::new(false);
    let check = |attrs: crate::fs::vfs::NodeAttrs, acls: &crate::fs::vfs::acl::Acls<'_>| {
        check_open_access_acl(attrs.attrs, acls.of(&attrs)?, O_WRONLY, &cred)
            .map_err(|errno| crate::fs::errno::Errno(errno as i32))?;
        crate::fs::attrs::inode_flags::may_change(attrs.flags).map_err(crate::fs::errno::Errno)?;
        if length > attrs.size && length > size_limit {
            exceeded.set(true);
            return Err(crate::fs::errno::Errno(super::errno::EFBIG));
        }
        Ok(())
    };
    let fixed = crate::fs::attrs::inode_flags::may_change(attrs.flags).map_err(crate::fs::errno::Errno);
    let result = fixed.and_then(|()| crate::fs::vfs::capability::end(&node)).and_then(|()| {
        crate::fs::vfs::acl::with_acls(&*fs, &cred, |acls| {
            crate::fs::vfs::FileSystem::resize(fs.as_ref(), &node, length, cred.clears_set_id(), &|attrs| check(attrs, acls))
        })
    });
    drop(writer);
    if exceeded.get() { super::resource::signal_fsize(); }
    match result.and_then(|()| settle_size(&*fs, &node)) {
        Ok(()) => tell_at(SyscallResult::Ok(0), &resolved, IN_MODIFY),
        Err(error) => SyscallResult::Err(error.into()),
    }
}

/// The memory file that a followed link of /proc/PID/fd leads to.
pub(crate) fn held_memory(
    resolved: &crate::fs::namei::Resolved<alloc::vec::Vec<u8>>,
) -> Option<&crate::ipc::shmem::ShmFile> {
    memory_file(resolved.held.as_ref()?)
}

/// The memory file that `fd` holds, also through O_PATH.
pub(crate) fn memory_file(fd: &crate::ipc::fd::FileDescriptor) -> Option<&crate::ipc::shmem::ShmFile> {
    let FdKind::Ipc(object) = &PathOnly::held(&fd.kind).unwrap_or(fd).kind else { return None };
    match object.as_any().downcast_ref() {
        Some(PathFile { node: virtual_node::SyntheticNode::Shared(file), .. }) => Some(file),
        _ => object.as_any().downcast_ref(),
    }
}

fn ufs_status(result: Result<(), u64>) -> SyscallResult {
    match result { Ok(()) => SyscallResult::Ok(0), Err(e) => SyscallResult::Err(e) }
}

pub(crate) fn fill_user_stat(mount: u64, attr: ufs_abi::payload::Attr, stat: &mut Stat) -> Result<(), u64> {
    // The daemon's own number: every copy of the mount shows the same files.
    stat.st_dev = crate::fs::vfs::mount::user_device(crate::fs::ufs::get(mount)?.id);
    stat.st_ino = attr.node;
    stat.st_mode = attr.mode;
    stat.st_nlink = attr.nlink as _;
    let attrs = crate::fs::ufs::path::attrs(attr);
    (stat.st_uid, stat.st_gid) = (attrs.uid, attrs.gid);
    stat.st_size = attr.size as i64;
    stat.st_blksize = 4096;
    stat.st_blocks = attr.size.div_ceil(512) as i64;
    stat.st_atime = (attr.atime_ns / 1_000_000_000) as i64;
    stat.st_atime_nsec = (attr.atime_ns % 1_000_000_000) as i64;
    stat.st_mtime = (attr.mtime_ns / 1_000_000_000) as i64;
    stat.st_mtime_nsec = (attr.mtime_ns % 1_000_000_000) as i64;
    stat.st_ctime = stat.st_mtime;
    stat.st_ctime_nsec = stat.st_mtime_nsec;
    Ok(())
}

fn user_statfs(mount: u64, node: u64) -> Result<Statfs, u64> {
    let bytes = crate::fs::ufs::path::request(mount, ufs_abi::Op::Statfs, node, &[])?;
    let mut r = ufs_abi::payload::Reader::new(&bytes);
    let stat = (|| -> Result<Statfs, ufs_abi::Error> {
        let bsize = r.u64()?;
        let stat = Statfs { kind: ufs_abi::payload::MAGIC as u64, bsize,
            blocks: r.u64()?, bfree: r.u64()?, bavail: r.u64()?, files: r.u64()?, ffree: r.u64()?,
            namelen: r.u64()?, frsize: bsize, ..Statfs::default() };
        r.finish()?;
        Ok(stat)
    })().map_err(|_| super::errno::EIO as u64)?;
    if stat.bsize == 0 || stat.namelen > ufs_abi::NAME_MAX as u64 { return Err(super::errno::EIO as u64); }
    mounted_statfs(usize::try_from(mount).map_err(|_| super::errno::ENOENT as u64)?, stat)
}

crate::syscall::plain_data::plain_data! {
    UtimeTimespec { tv_sec, tv_nsec }
}
