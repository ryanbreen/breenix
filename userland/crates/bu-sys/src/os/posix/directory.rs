//! Descriptor-relative lookup, enumeration, and removal keep working
//! when another directory replaces the original path.
use super::{abi, checked};
use crate::Status;
use std::{
    ffi::{c_char, c_void, CStr, CString, OsStr, OsString},
    fs::File,
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

// POSIX openat, fstatat, faccessat, unlinkat, and directory streams.
// status_fields, pinned_entries, and remaining_names exercise these calls.
extern "C" {
    fn openat(dir: i32, path: *const c_char, flags: i32, ...) -> i32;
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "fstatat$INODE64"
    )]
    fn fstatat(dir: i32, path: *const c_char, out: *mut abi::Stat, flags: i32) -> i32;
    fn faccessat(dir: i32, path: *const c_char, mode: i32, flags: i32) -> i32;
    fn fchownat(dir: i32, path: *const c_char, uid: u32, gid: u32, flags: i32) -> i32;
    fn unlinkat(dir: i32, path: *const c_char, flags: i32) -> i32;
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "fdopendir$INODE64"
    )]
    fn fdopendir(fd: i32) -> *mut c_void;
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "readdir$INODE64"
    )]
    fn readdir(stream: *mut c_void) -> *const c_char;
    fn closedir(stream: *mut c_void) -> i32;
    // archive_entries exercises these.
    fn mkdirat(dir: i32, path: *const c_char, mode: abi::Mode) -> i32;
    fn symlinkat(target: *const c_char, dir: i32, path: *const c_char) -> i32;
    fn readlinkat(dir: i32, path: *const c_char, out: *mut u8, len: usize) -> isize;
    fn renameat(from: i32, old: *const c_char, to: i32, new: *const c_char) -> i32;
    fn linkat(from: i32, old: *const c_char, to: i32, new: *const c_char, flags: i32) -> i32;
    #[cfg(target_os = "macos")]
    fn mkfifoat(dir: i32, path: *const c_char, mode: abi::Mode) -> i32;
    #[cfg(not(target_os = "macos"))]
    fn mknodat(dir: i32, path: *const c_char, mode: abi::Mode, device: abi::Device) -> i32;
}

/// A path relative to an open directory, or to the current one. No call
/// except `is_writable`, `pin_directory`, `open_write`, `open_read(true, _)`,
/// `pin(true, _)`, and `open_component(true)` follows a final symbolic link.
/// Std resolves whole paths, so it has no safe equivalent of these calls.
#[derive(Clone, Copy)]
pub struct Entry<'a> {
    pub parent: Option<&'a File>,
    pub name: &'a Path,
}

impl Entry<'_> {
    /// The directory number, and a name that stays terminated while held.
    fn parts(&self) -> io::Result<(i32, CString)> {
        let dir = self.parent.map_or(abi::AT_FDCWD, AsRawFd::as_raw_fd);
        Ok((dir, CString::new(self.name.as_os_str().as_bytes())?))
    }

    pub fn status(&self) -> io::Result<Status> {
        let (dir, name) = self.parts()?;
        let mut out = MaybeUninit::<abi::Stat>::zeroed();
        // SAFETY: the call reads the terminated name and writes one record
        // no larger than Stat. Both outlive it. Std has no stat relative to
        // a directory.
        checked(unsafe {
            fstatat(
                dir,
                name.as_ptr(),
                out.as_mut_ptr(),
                abi::AT_SYMLINK_NOFOLLOW,
            )
        })?;
        // SAFETY: Stat holds only integers, so the zeroed record was valid
        // before the call filled it. Core has no safe zeroed value.
        let s = unsafe { out.assume_init() };
        #[cfg(target_os = "macos")]
        let (st_dev, st_rdev) = (s.dev as u64, s.rdev as u64);
        #[cfg(not(target_os = "macos"))]
        let (st_dev, st_rdev) = (s.dev, s.rdev);
        #[cfg(target_os = "linux")]
        let st_mode = s.mode;
        #[cfg(not(target_os = "linux"))]
        let st_mode = u32::from(s.mode);
        #[cfg(any(target_os = "macos", all(target_os = "linux", target_arch = "aarch64")))]
        let st_nlink = u64::from(s.nlink);
        #[cfg(any(
            target_os = "freebsd",
            all(target_os = "linux", target_arch = "x86_64")
        ))]
        let st_nlink = s.nlink;
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        let st_blksize = s.blksize;
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        let st_blksize = i64::from(s.blksize);
        Ok(Status {
            st_dev,
            st_ino: s.ino,
            st_mode,
            st_nlink,
            st_uid: s.uid,
            st_gid: s.gid,
            st_rdev,
            st_size: s.size,
            st_blksize,
            st_blocks: s.blocks,
            st_atime: s.accessed.sec,
            st_atime_nsec: s.accessed.nsec,
            st_mtime: s.modified.sec,
            st_mtime_nsec: s.modified.nsec,
            st_ctime: s.changed.sec,
            st_ctime_nsec: s.changed.nsec,
        })
    }

    /// Exclusive creation relative to the pinned parent, including for dangling links.
    pub fn create_new(&self, mode: u32) -> io::Result<File> {
        self.output(abi::O_CREAT | abi::O_EXCL, mode)
    }

    /// Open relative to the pinned parent without following links or waiting on a FIFO.
    pub fn open_read_nofollow(&self) -> io::Result<File> {
        self.open(abi::O_NOFOLLOW | abi::O_NONBLOCK, 0)
    }

    /// Open for reading without waiting on a FIFO, following a final link
    /// only on request, and accepting only a directory on request.
    pub fn open_read(&self, follow: bool, directory: bool) -> io::Result<File> {
        self.open(abi::O_NONBLOCK | Self::lookup(follow, directory), 0)
    }

    /// `open_read` for a handle that names the file but cannot read it,
    /// which needs no permission on the file and opens no device. Without
    /// `follow`, a final link is itself the file.
    #[cfg(target_os = "linux")]
    pub fn pin(&self, follow: bool, directory: bool) -> io::Result<File> {
        self.open(abi::O_PATH | Self::lookup(follow, directory), 0)
    }

    fn lookup(follow: bool, directory: bool) -> u32 {
        let link = if follow { 0 } else { abi::O_NOFOLLOW };
        link | if directory { abi::O_DIRECTORY } else { 0 }
    }

    /// Inspect the opened file before truncating. A substituted FIFO must not block.
    pub fn open_write_nofollow(&self) -> io::Result<File> {
        self.output(abi::O_NONBLOCK, 0)
    }

    /// Open a device or pipe for writing. This follows links, and waits for
    /// the reader of a FIFO.
    pub fn open_write(&self) -> io::Result<File> {
        self.open(abi::O_WRONLY, 0)
    }

    fn output(&self, extra: u32, mode: u32) -> io::Result<File> {
        self.open(abi::O_WRONLY | abi::O_NOFOLLOW | extra, mode)
    }

    fn open(&self, flags: u32, mode: u32) -> io::Result<File> {
        let (dir, name) = self.parts()?;
        let flags = flags | abi::O_CLOEXEC;
        // SAFETY: openat(2) only reads the terminated name, which outlives the
        // call, and takes the creation mode as a promoted integer. Std has no
        // open relative to a directory.
        let fd = unsafe { openat(dir, name.as_ptr(), flags as i32, mode & 0o7777) };
        checked(fd)?;
        // SAFETY: the open succeeded, so fd is a new descriptor with no other
        // owner. Std takes ownership of a number only through this call.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub fn set_owner_nofollow(&self, uid: u32, gid: u32) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        // SAFETY: fchownat(2) only reads the terminated name, which outlives
        // the call. Std has no chown relative to a directory.
        checked(unsafe { fchownat(dir, name.as_ptr(), uid, gid, abi::AT_SYMLINK_NOFOLLOW) })
    }

    pub fn create_directory(&self, mode: u32) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        // SAFETY: mkdirat(2) only reads the terminated name, which outlives
        // the call. Std has no mkdir relative to a directory.
        checked(unsafe { mkdirat(dir, name.as_ptr(), mode as abi::Mode) })
    }

    /// Create a special node. Permissions are subject to the umask.
    #[cfg(not(target_os = "macos"))]
    pub fn make_node(&self, mode: u32, device: u64) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        // SAFETY: mknodat(2) only reads the terminated name, which outlives
        // the call. Std cannot create special nodes.
        checked(unsafe { mknodat(dir, name.as_ptr(), mode as abi::Mode, device) })
    }

    /// Create a FIFO. Permissions are subject to the umask. Other special
    /// nodes have no call relative to a directory on this host.
    #[cfg(target_os = "macos")]
    pub fn make_node(&self, mode: u32, _: u64) -> io::Result<()> {
        if mode & abi::S_IFMT != abi::S_IFIFO {
            return Err(io::Error::other("host does not support mknodat"));
        }
        let (dir, name) = self.parts()?;
        // SAFETY: mkfifoat(2) only reads the terminated name, which outlives
        // the call. Std cannot create a FIFO on a stable toolchain.
        checked(unsafe { mkfifoat(dir, name.as_ptr(), (mode & 0o7777) as abi::Mode) })
    }

    /// Create a symbolic link that stores `target` verbatim.
    pub fn symlink(&self, target: &OsStr) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        let target = CString::new(target.as_bytes())?;
        // SAFETY: symlinkat(2) only reads the two terminated strings, which
        // outlive the call. Std has no symlink relative to a directory.
        checked(unsafe { symlinkat(target.as_ptr(), dir, name.as_ptr()) })
    }

    /// The target of a symbolic link, cut off after `limit` bytes.
    pub fn read_link(&self, limit: usize) -> io::Result<Vec<u8>> {
        let (dir, name) = self.parts()?;
        let mut target = vec![0; limit];
        // SAFETY: readlinkat(2) reads the terminated name and writes at most
        // target.len() bytes to that private buffer. Std has no readlink
        // relative to a directory.
        let len = unsafe { readlinkat(dir, name.as_ptr(), target.as_mut_ptr(), target.len()) };
        target.truncate(usize::try_from(len).map_err(|_| io::Error::last_os_error())?);
        Ok(target)
    }

    /// Give this entry, not the target of a link, a second name.
    pub fn link_to(&self, new: &Entry<'_>) -> io::Result<()> {
        let ((from, old), (to, name)) = (self.parts()?, new.parts()?);
        // SAFETY: linkat(2) only reads the two terminated names, which outlive
        // the call. Std has no link relative to a directory.
        checked(unsafe { linkat(from, old.as_ptr(), to, name.as_ptr(), 0) })
    }

    pub fn rename(&self, new: &Entry<'_>) -> io::Result<()> {
        let ((from, old), (to, name)) = (self.parts()?, new.parts()?);
        // SAFETY: renameat(2) only reads the two terminated names, which
        // outlive the call. Std has no rename relative to a directory.
        checked(unsafe { renameat(from, old.as_ptr(), to, name.as_ptr()) })
    }

    /// Move a finished file to its final name, replacing one only on request.
    /// POSIX linkat(2) creates a name without following the source or
    /// replacing the leaf, so no host needs a nonportable rename flag.
    pub fn publish(&self, new: &Entry<'_>, replace: bool) -> io::Result<()> {
        if replace {
            return self.rename(new);
        }
        self.link_to(new)?;
        self.remove(false)
    }

    /// Open a directory the caller extracts into.
    pub fn open_component(&self, follow: bool) -> io::Result<File> {
        self.open_dir(if follow { 0 } else { abi::O_NOFOLLOW })
    }

    pub fn open_directory(&self) -> io::Result<File> {
        self.open_dir(abi::O_NOFOLLOW)
    }

    /// Linux O_PATH and macOS O_SEARCH allow lookup without directory
    /// read permission. FreeBSD still uses a read-only open.
    pub fn pin_directory(&self) -> io::Result<File> {
        self.open_dir(PIN)
    }

    pub fn pin_directory_nofollow(&self) -> io::Result<File> {
        self.open_dir(PIN | abi::O_NOFOLLOW)
    }

    fn open_dir(&self, mode: u32) -> io::Result<File> {
        self.open(abi::O_DIRECTORY | mode, 0)
    }

    pub fn is_writable(&self) -> bool {
        self.parts().is_ok_and(|(dir, name)| {
            // This follows the final link.
            // SAFETY: faccessat(2) only reads the terminated name, which
            // outlives the call. Std has no access check.
            unsafe { faccessat(dir, name.as_ptr(), abi::W_OK as i32, 0) == 0 }
        })
    }

    pub fn remove(&self, directory: bool) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        let flags = if directory { abi::AT_REMOVEDIR } else { 0 };
        // SAFETY: unlinkat(2) only reads the terminated name, which outlives
        // the call. Std has no removal relative to a directory.
        checked(unsafe { unlinkat(dir, name.as_ptr(), flags) })
    }
}

#[cfg(target_os = "linux")]
const PIN: u32 = abi::O_PATH;
#[cfg(target_os = "macos")]
const PIN: u32 = abi::O_SEARCH;
#[cfg(target_os = "freebsd")]
const PIN: u32 = 0;

struct Stream(*mut c_void);
impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: a Stream holds a stream from a successful fdopendir(3) and
        // closes it once. Std wraps only streams it opened itself by path.
        unsafe { closedir(self.0) };
    }
}

/// Consume the remaining names at the shared file offset, excluding . and ..
pub fn directory_names(dir: &File) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    visit_directory(dir.try_clone()?, |name| {
        names.push(name.to_owned());
        Ok(true)
    })?;
    Ok(names)
}

/// Consume a directory stream, stopping when the visitor returns false.
/// Use an independent open if the caller needs another pass after stopping.
pub fn visit_directory(
    copy: File,
    mut visit: impl FnMut(&OsStr) -> io::Result<bool>,
) -> io::Result<()> {
    // SAFETY: fdopendir(3) takes the number of a live descriptor. On failure
    // copy still owns it, and on success it is released below. Std reads a
    // directory only by path.
    let raw = unsafe { fdopendir(copy.as_raw_fd()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _ = copy.into_raw_fd();
    let stream = Stream(raw);
    loop {
        // Clear errno so an enumeration error cannot look like end of stream.
        crate::errno::clear();
        // SAFETY: stream holds a live directory stream that only this loop
        // uses. Std reads a directory only by path.
        let record = unsafe { readdir(stream.0) };
        if record.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(0) {
                Ok(())
            } else {
                Err(error)
            };
        }
        // SAFETY: a non-null record holds a terminated d_name at NAME_OFFSET,
        // valid until the next readdir(3), which the borrow ends before. Core
        // finds a terminator behind a pointer only through this call.
        let name = unsafe { CStr::from_ptr(record.add(abi::NAME_OFFSET)) }.to_bytes();
        if name != b"." && name != b".." && !visit(OsStr::from_bytes(name))? {
            return Ok(());
        }
    }
}
