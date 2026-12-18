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
    // readdir(3) requires clearing thread-local errno before the call.
    // The errno accessors also used by configuration queries are checked
    // by remaining_names after a failed directory open.
    #[cfg_attr(target_os = "linux", link_name = "__errno_location")]
    #[cfg_attr(not(target_os = "linux"), link_name = "__error")]
    pub(super) fn errno_slot() -> *mut i32;
}

#[derive(Clone, Copy)]
pub struct Entry<'a> {
    pub parent: Option<&'a File>,
    pub name: &'a Path,
}

impl Entry<'_> {
    fn parts(&self) -> io::Result<(i32, CString)> {
        let dir = self.parent.map_or(abi::AT_FDCWD, AsRawFd::as_raw_fd);
        Ok((dir, CString::new(self.name.as_os_str().as_bytes())?))
    }

    pub fn status(&self) -> io::Result<Status> {
        let (dir, name) = self.parts()?;
        let mut out = MaybeUninit::<abi::Stat>::zeroed();
        // SAFETY: fstatat writes the native record on success. Unused tail
        // fields start zeroed, and the path is terminated for the call.
        let s = unsafe {
            checked(fstatat(
                dir,
                name.as_ptr(),
                out.as_mut_ptr(),
                abi::AT_SYMLINK_NOFOLLOW,
            ))?;
            out.assume_init()
        };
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

    /// Inspect the opened file before truncating. A substituted FIFO must not block.
    pub fn open_write_nofollow(&self) -> io::Result<File> {
        self.output(abi::O_NONBLOCK, 0)
    }

    fn output(&self, extra: u32, mode: u32) -> io::Result<File> {
        let (dir, name) = self.parts()?;
        let flags = abi::O_WRONLY | abi::O_NOFOLLOW | abi::O_CLOEXEC | extra;
        // SAFETY: openat(2) takes the creation mode as a promoted integer.
        let fd = unsafe { openat(dir, name.as_ptr(), flags as i32, mode & 0o7777) };
        checked(fd)?;
        // SAFETY: the successful open transfers a new descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub fn set_owner_nofollow(&self, uid: u32, gid: u32) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        // SAFETY: POSIX fchownat borrows the live parent and terminated name.
        checked(unsafe { fchownat(dir, name.as_ptr(), uid, gid, abi::AT_SYMLINK_NOFOLLOW) })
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
        let (dir, name) = self.parts()?;
        let flags = abi::O_DIRECTORY | abi::O_CLOEXEC | mode;
        // SAFETY: no creation flag, so openat takes no mode argument.
        let fd = unsafe { openat(dir, name.as_ptr(), flags as i32) };
        checked(fd)?;
        // SAFETY: openat returned a fresh descriptor.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    pub fn is_writable(&self) -> bool {
        self.parts().is_ok_and(|(dir, name)| {
            // SAFETY: the path lives through the call. Follow the final link.
            unsafe { faccessat(dir, name.as_ptr(), abi::W_OK as i32, 0) == 0 }
        })
    }

    pub fn remove(&self, directory: bool) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        let flags = if directory { abi::AT_REMOVEDIR } else { 0 };
        // SAFETY: the path lives through the call.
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
        // SAFETY: fdopendir took ownership of the duplicate on success.
        unsafe {
            closedir(self.0);
        }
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
    // SAFETY: on failure copy retains ownership. On success the stream owns it.
    let raw = unsafe { fdopendir(copy.as_raw_fd()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _ = copy.into_raw_fd();
    let stream = Stream(raw);
    loop {
        // SAFETY: the stream is live and private to this loop. Capture errno
        // immediately so an enumeration error cannot look like end of stream.
        let record = unsafe {
            *errno_slot() = 0;
            readdir(stream.0)
        };
        if record.is_null() {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(0) {
                Ok(())
            } else {
                Err(error)
            };
        }
        // SAFETY: d_name is terminated and remains valid until the next read.
        let name = unsafe { CStr::from_ptr(record.add(abi::NAME_OFFSET)) }.to_bytes();
        if name != b"." && name != b".." && !visit(OsStr::from_bytes(name))? {
            return Ok(());
        }
    }
}
