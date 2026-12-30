//! Filesystem syscall wrappers
//!
//! Provides safe wrappers around file-related system calls:
//! - open: Open a file and get a file descriptor
//! - read: Read data from a file descriptor (file-specific variant)
//! - fstat: Get file metadata
//! - lseek: Reposition file offset
//! - close: Close a file descriptor (re-exported from io)
//!
//! Also provides the [`File`] RAII wrapper for automatic close-on-drop.

use crate::error::Error;
use crate::syscall::{nr, raw};
use crate::types::{Fd, OwnedFd};

// Re-export close from io module for convenience
pub use crate::io::close;
mod xattr;
pub use xattr::*;

/// Maximum path length for stack-allocated C-string buffers.
const CPATH_MAX: usize = 256;

/// Stack-allocated null-terminated C string for kernel syscalls.
///
/// Kernel syscalls expect null-terminated strings (C convention),
/// but Rust `&str` is NOT null-terminated. Without an explicit null
/// terminator, the compiler may optimize away zero bytes following
/// the string data in stack buffers, causing the kernel to read
/// garbage bytes past the end of the path.
struct CPath {
    buf: [u8; CPATH_MAX],
}

impl CPath {
    /// Create a null-terminated C string from path bytes.
    ///
    /// Returns `Err(ENAMETOOLONG)` if the path exceeds `CPATH_MAX - 1` bytes.
    #[inline]
    fn new(path: impl AsRef<[u8]>) -> Result<Self, Error> {
        let bytes = path.as_ref();
        let len = bytes.len();
        if len >= CPATH_MAX {
            return Err(Error::Os(crate::errno::Errno::from_raw(36))); // ENAMETOOLONG
        }
        let mut buf = [0u8; CPATH_MAX];
        buf[..len].copy_from_slice(bytes);
        // Force the null terminator write — write_volatile prevents the
        // compiler from optimizing it away, which is critical when the
        // asm! block in the syscall wrapper reads memory via this pointer.
        unsafe { core::ptr::write_volatile(buf.as_mut_ptr().add(len), 0u8); }
        Ok(CPath { buf })
    }

    #[inline]
    fn as_u64(&self) -> u64 {
        self.buf.as_ptr() as u64
    }
}

// mount(2)'s mountflags. The names and meanings are the page's; the values are
// the Linux system call ABI's.
/// Mount the filesystem read-only.
pub const MS_RDONLY: u64 = 1;
/// Ignore set-user-ID and set-group-ID bits when running programs.
pub const MS_NOSUID: u64 = 2;
/// Allow no access to device special files.
pub const MS_NODEV: u64 = 4;
/// Allow no program to run.
pub const MS_NOEXEC: u64 = 8;
/// Change the flags and data of an existing mount.
pub const MS_REMOUNT: u64 = 0x20;
/// Make a directory subtree visible at another point.
pub const MS_BIND: u64 = 0x1000;
/// Move an existing mount.
pub const MS_MOVE: u64 = 0x2000;
/// umount2(2): end a filesystem that a process serves although files are open on it.
pub const MNT_FORCE: u32 = 1;
/// umount2(2): detach now, and clean up once the mount is no longer busy.
pub const MNT_DETACH: u32 = 2;

/// Mount a filesystem using the Linux-compatible mount ABI.
///
/// # Safety
/// `data` must be null or point to the complete filesystem-specific mount data,
/// readable until this call returns. For `ufs` it points to a native-endian u32
/// containing the caller's open `/dev/ufs` descriptor (docs/fs/ufs.md).
pub unsafe fn mount(
    source: &str,
    target: &str,
    filesystem: &str,
    flags: u64,
    data: *const core::ffi::c_void,
) -> Result<(), Error> {
    for value in [source, target, filesystem] {
        if value.as_bytes().contains(&0) {
            return Err(Error::Os(crate::errno::Errno::from_raw(22)));
        }
    }
    let source = CPath::new(source)?;
    let target = CPath::new(target)?;
    let filesystem = CPath::new(filesystem)?;
    let ret = unsafe {
        raw::syscall5(nr::MOUNT, source.as_u64(), target.as_u64(), filesystem.as_u64(), flags, data as u64)
    } as i64;
    Error::from_syscall(ret)?;
    Ok(())
}

/// Unmount a filesystem. Flags are the Linux-compatible umount2 flags.
pub fn umount2(target: &str, flags: u32) -> Result<(), Error> {
    if target.as_bytes().contains(&0) {
        return Err(Error::Os(crate::errno::Errno::from_raw(22)));
    }
    let target = CPath::new(target)?;
    let ret = unsafe { raw::syscall2(nr::UMOUNT2, target.as_u64(), flags as u64) } as i64;
    Error::from_syscall(ret)?;
    Ok(())
}

/// Do not follow the final symlink in pathname metadata requests.
pub const AT_SYMLINK_NOFOLLOW: u32 = 0x100;

/// AT_FDCWD: Use current working directory for *at syscall variants (ARM64 Linux)
#[cfg(target_arch = "aarch64")]
const AT_FDCWD: u64 = (-100i64) as u64;
/// AT_REMOVEDIR flag for unlinkat (behave like rmdir)
pub const AT_REMOVEDIR: u32 = 0x200;

/// Open flags (POSIX compatible)
pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_CREAT: u32 = 0x40;
pub const O_EXCL: u32 = 0x80;
pub const O_TRUNC: u32 = 0x200;
pub const O_APPEND: u32 = 0x400;
/// O_NONBLOCK - non-blocking I/O (important for FIFOs)
pub const O_NONBLOCK: u32 = 0x800;
/// Resolve a path without opening its contents.
pub const O_PATH: u32 = 0x200000;
/// open(2), Rust libc Linux O_NOATIME on both architectures.
pub const O_NOATIME: u32 = 0x40000;
#[cfg(target_arch = "x86_64")]
pub const O_NOFOLLOW: u32 = 0x20000;
#[cfg(target_arch = "aarch64")]
pub const O_NOFOLLOW: u32 = 0x8000;
pub const AT_EMPTY_PATH: u32 = 0x1000;
/// O_DIRECTORY - must be a directory
#[cfg(target_arch = "x86_64")]
pub const O_DIRECTORY: u32 = 0x10000;
#[cfg(target_arch = "aarch64")]
pub const O_DIRECTORY: u32 = 0x4000;

/// Access mode constants for access() syscall
pub const F_OK: u32 = 0;  // Test for existence
pub const R_OK: u32 = 4;  // Test for read permission
pub const W_OK: u32 = 2;  // Test for write permission
pub const X_OK: u32 = 1;  // Test for execute permission

/// Seek whence values
pub const SEEK_SET: i32 = 0;
pub const SEEK_CUR: i32 = 1;
pub const SEEK_END: i32 = 2;
// Rust libc Linux constants, lseek(2), and POSIX.1-2024 lseek.
pub const SEEK_DATA: i32 = 3;
pub const SEEK_HOLE: i32 = 4;

/// File type mode constants (for st_mode interpretation)
pub const S_IFMT: u32 = 0o170000;   // File type mask
pub const S_IFSOCK: u32 = 0o140000; // Socket
pub const S_IFLNK: u32 = 0o120000;  // Symbolic link
pub const S_IFREG: u32 = 0o100000;  // Regular file
pub const S_IFBLK: u32 = 0o060000;  // Block device
pub const S_IFDIR: u32 = 0o040000;  // Directory
pub const S_IFCHR: u32 = 0o020000;  // Character device
pub const S_IFIFO: u32 = 0o010000;  // FIFO (pipe)

/// stat structure (Linux x86_64 ABI, 144 bytes)
#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Stat {
    pub st_dev: u64,
    pub st_ino: u64,
    pub st_nlink: u64,
    pub st_mode: u32,
    pub st_uid: u32,
    pub st_gid: u32,
    _pad0: u32,
    pub st_rdev: u64,
    pub st_size: i64,
    pub st_blksize: i64,
    pub st_blocks: i64,
    pub st_atime: i64,
    pub st_atime_nsec: i64,
    pub st_mtime: i64,
    pub st_mtime_nsec: i64,
    pub st_ctime: i64,
    pub st_ctime_nsec: i64,
    _reserved: [i64; 3],
}

/// stat structure (Linux aarch64 ABI, 128 bytes).
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Stat {
    pub st_dev: u64,
    pub st_ino: u64,
    pub st_mode: u32,
    pub st_nlink: u32,
    pub st_uid: u32,
    pub st_gid: u32,
    pub st_rdev: u64,
    _pad1: u64,
    pub st_size: i64,
    pub st_blksize: i32,
    _pad2: i32,
    pub st_blocks: i64,
    pub st_atime: i64,
    pub st_atime_nsec: i64,
    pub st_mtime: i64,
    pub st_mtime_nsec: i64,
    pub st_ctime: i64,
    pub st_ctime_nsec: i64,
    _reserved: [u32; 2],
}

#[cfg(target_arch = "x86_64")]
const _: () = assert!(core::mem::size_of::<Stat>() == 144);
#[cfg(target_arch = "aarch64")]
const _: () = assert!(core::mem::size_of::<Stat>() == 128);

impl Stat {
    /// Create a zeroed Stat structure
    pub const fn new() -> Self {
        Self {
            st_dev: 0,
            st_ino: 0,
            st_nlink: 0,
            st_mode: 0,
            st_uid: 0,
            st_gid: 0,
            #[cfg(target_arch = "x86_64")]
            _pad0: 0,
            #[cfg(target_arch = "aarch64")]
            _pad1: 0,
            #[cfg(target_arch = "aarch64")]
            _pad2: 0,
            st_rdev: 0,
            st_size: 0,
            st_blksize: 0,
            st_blocks: 0,
            st_atime: 0,
            st_atime_nsec: 0,
            st_mtime: 0,
            st_mtime_nsec: 0,
            st_ctime: 0,
            st_ctime_nsec: 0,
            #[cfg(target_arch = "x86_64")]
            _reserved: [0; 3],
            #[cfg(target_arch = "aarch64")]
            _reserved: [0; 2],
        }
    }

    /// Check if this is a regular file
    pub fn is_file(&self) -> bool {
        (self.st_mode & S_IFMT) == S_IFREG
    }

    /// Check if this is a directory
    pub fn is_dir(&self) -> bool {
        (self.st_mode & S_IFMT) == S_IFDIR
    }

    /// Check if this is a symbolic link
    pub fn is_symlink(&self) -> bool {
        (self.st_mode & S_IFMT) == S_IFLNK
    }
}

/// Open a file and return a file descriptor.
///
/// # Arguments
/// * `path` - Path to the file (null-terminated)
/// * `flags` - Open flags (O_RDONLY, O_WRONLY, O_RDWR, etc.)
///
/// # Returns
/// File descriptor on success, Error on failure.
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// let fd = open("/hello.txt\0", O_RDONLY)?;
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn open(path: &str, flags: u32) -> Result<Fd, Error> {
    // With O_CREAT a new file gets 0666 less the process umask, as creat()
    // and C's fopen() give; use open_with_mode for any other mode.
    const DEFAULT_CREATE_MODE: u64 = 0o666;
    let cpath = CPath::new(path)?;
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall3(nr::OPEN, cpath.as_u64(), flags as u64, DEFAULT_CREATE_MODE) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall4(nr::OPENAT, AT_FDCWD, cpath.as_u64(), flags as u64, DEFAULT_CREATE_MODE) as i64 }
    };
    Error::from_syscall(ret).map(Fd::from_raw)
}

/// Open a file with mode (for O_CREAT).
///
/// # Arguments
/// * `path` - Path to the file (null-terminated)
/// * `flags` - Open flags (O_RDONLY, O_WRONLY, O_RDWR, O_CREAT, etc.)
/// * `mode` - File permissions if creating (e.g., 0o644)
///
/// # Returns
/// File descriptor on success, Error on failure.
#[inline]
pub fn open_with_mode(path: &str, flags: u32, mode: u32) -> Result<Fd, Error> {
    let cpath = CPath::new(path)?;
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall3(nr::OPEN, cpath.as_u64(), flags as u64, mode as u64) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall4(nr::OPENAT, AT_FDCWD, cpath.as_u64(), flags as u64, mode as u64) as i64 }
    };
    Error::from_syscall(ret).map(Fd::from_raw)
}

/// Resolve a name relative to a held directory. Mode applies with O_CREAT.
pub fn openat(dir: Fd, path: &str, flags: u32, mode: u32) -> Result<Fd, Error> {
    let path = CPath::new(path)?;
    // SAFETY: CPath keeps the NUL-terminated name alive through OPENAT.
    let ret = unsafe { raw::syscall4(nr::OPENAT, dir.raw(), path.as_u64(), flags as u64, mode as u64) };
    Error::from_syscall(ret as i64).map(Fd::from_raw)
}

/// Inspect a name relative to a held directory.
pub fn fstatat(dir: Fd, path: &str, flags: u32) -> Result<Stat, Error> {
    let path = CPath::new(path)?;
    let mut stat = Stat::new();
    // SAFETY: CPath supplies a NUL-terminated name and &mut stat supplies
    // a writable, aligned Stat buffer for the duration of NEWFSTATAT.
    let ret = unsafe {
        raw::syscall4(nr::NEWFSTATAT, dir.raw(), path.as_u64(), &mut stat as *mut Stat as u64, flags as u64)
    };
    Error::from_syscall(ret as i64)?;
    Ok(stat)
}

/// Remove a name relative to a held directory. Use AT_REMOVEDIR for directories.
pub fn unlinkat(dir: Fd, path: &str, flags: u32) -> Result<(), Error> {
    let path = CPath::new(path)?;
    // SAFETY: CPath keeps the NUL-terminated name alive through UNLINKAT.
    let ret = unsafe { raw::syscall3(nr::UNLINKAT, dir.raw(), path.as_u64(), flags as u64) };
    Error::from_syscall(ret as i64).map(|_| ())
}

/// Check user's permissions for a file.
///
/// # Arguments
/// * `path` - Path to the file (null-terminated string)
/// * `mode` - Access mode to check (F_OK, R_OK, W_OK, X_OK or combination)
///
/// # Returns
/// * `Ok(())` - Access is allowed
/// * `Err(error)` - Access denied or file doesn't exist
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// // Check if file exists
/// access("/hello.txt\0", F_OK)?;
///
/// // Check if file is readable and writable
/// access("/hello.txt\0", R_OK | W_OK)?;
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn access(path: impl AsRef<[u8]>, mode: u32) -> Result<(), Error> {
    let cpath = CPath::new(path)?;
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall2(nr::ACCESS, cpath.as_u64(), mode as u64) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall4(nr::FACCESSAT, AT_FDCWD, cpath.as_u64(), mode as u64, 0) as i64 }
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Read from a file descriptor into a buffer.
///
/// This uses the SYS_READ syscall (syscall 0) which is already implemented
/// in the io module, but we provide this here for consistency with the fs module API.
///
/// # Arguments
/// * `fd` - File descriptor to read from
/// * `buf` - Buffer to read data into
///
/// # Returns
/// Number of bytes read on success, Error on failure.
#[inline]
pub fn read(fd: Fd, buf: &mut [u8]) -> Result<usize, Error> {
    let ret = unsafe {
        raw::syscall3(
            nr::READ,
            fd.raw(),
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
        ) as i64
    };
    Error::from_syscall(ret).map(|n| n as usize)
}

/// Get file status (fstat).
///
/// # Arguments
/// * `fd` - File descriptor
///
/// # Returns
/// Stat structure on success, Error on failure.
#[inline]
pub fn fstat(fd: Fd) -> Result<Stat, Error> {
    let mut stat = Stat::new();
    let ret = unsafe {
        raw::syscall2(
            nr::FSTAT,
            fd.raw(),
            &mut stat as *mut Stat as u64,
        ) as i64
    };
    Error::from_syscall(ret)?;
    Ok(stat)
}

/// Filesystem statistics as fstatfs reports them (Linux `struct statfs`,
/// the asm-generic layout x86-64 and aarch64 share).
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct Statfs {
    pub f_type: i64,
    pub f_bsize: i64,
    pub f_blocks: u64,
    pub f_bfree: u64,
    pub f_bavail: u64,
    pub f_files: u64,
    pub f_ffree: u64,
    pub f_fsid: [i32; 2],
    pub f_namelen: i64,
    pub f_frsize: i64,
    pub f_flags: i64,
    pub f_spare: [i64; 4],
}

/// Report the filesystem holding an open file or directory.
pub fn fstatfs(fd: Fd) -> Result<Statfs, Error> {
    let mut buf = Statfs::default();
    let ret = unsafe {
        raw::syscall2(
            nr::FSTATFS,
            fd.raw(),
            &mut buf as *mut Statfs as u64,
        ) as i64
    };
    Error::from_syscall(ret)?;
    Ok(buf)
}

/// Reposition read/write file offset.
///
/// # Arguments
/// * `fd` - File descriptor
/// * `offset` - Offset value
/// * `whence` - SEEK_SET, SEEK_CUR, SEEK_END, SEEK_DATA, or SEEK_HOLE
///
/// # Returns
/// New file position on success, Error on failure.
#[inline]
pub fn lseek(fd: Fd, offset: i64, whence: i32) -> Result<u64, Error> {
    let ret = unsafe {
        raw::syscall3(
            nr::LSEEK,
            fd.raw(),
            offset as u64,
            whence as u64,
        ) as i64
    };
    Error::from_syscall(ret)
}

/// Write to a file descriptor.
///
/// # Arguments
/// * `fd` - File descriptor to write to
/// * `buf` - Buffer containing data to write
///
/// # Returns
/// Number of bytes written on success, Error on failure.
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// use libbreenix::io::close;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// let fd = open_with_mode("/newfile.txt\0", O_WRONLY | O_CREAT, 0o644)?;
/// let n = write(fd, b"Hello, world!")?;
/// close(fd)?;
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn write(fd: Fd, buf: &[u8]) -> Result<usize, Error> {
    let ret = unsafe {
        raw::syscall3(
            nr::WRITE,
            fd.raw(),
            buf.as_ptr() as u64,
            buf.len() as u64,
        ) as i64
    };
    Error::from_syscall(ret).map(|n| n as usize)
}

// fallocate(2) modes. BreenFS refuses COLLAPSE_RANGE and INSERT_RANGE.
pub const FALLOC_FL_KEEP_SIZE: u32 = 0x01;
pub const FALLOC_FL_PUNCH_HOLE: u32 = 0x02;
pub const FALLOC_FL_COLLAPSE_RANGE: u32 = 0x08;
pub const FALLOC_FL_ZERO_RANGE: u32 = 0x10;
pub const FALLOC_FL_INSERT_RANGE: u32 = 0x20;

pub fn fallocate(fd: Fd, mode: u32, offset: i64, len: i64) -> Result<(), Error> {
    let ret = unsafe { raw::syscall4(nr::FALLOCATE, fd.raw(), mode.into(), offset as u64, len as u64) };
    Error::from_syscall(ret as i64).map(drop)
}

// Directory entry file type constants (d_type values)
/// Unknown file type
pub const DT_UNKNOWN: u8 = 0;
/// FIFO (named pipe)
pub const DT_FIFO: u8 = 1;
/// Character device
pub const DT_CHR: u8 = 2;
/// Directory
pub const DT_DIR: u8 = 4;
/// Block device
pub const DT_BLK: u8 = 6;
/// Regular file
pub const DT_REG: u8 = 8;
/// Symbolic link
pub const DT_LNK: u8 = 10;
/// Socket
pub const DT_SOCK: u8 = 12;

/// One directory entry of a getdents64 reply.
///
/// The kernel writes each as a variable-length record:
/// - offset 0: d_ino (u64) - inode number
/// - offset 8: d_off (i64) - offset to next entry
/// - offset 16: d_reclen (u16) - length of this record, padded to 8 bytes
/// - offset 18: d_type (u8) - file type
/// - offset 19: d_name[...] - null-terminated filename
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dirent64<'a> {
    /// Inode number
    pub d_ino: u64,
    /// Offset to next dirent (position cookie)
    pub d_off: i64,
    /// Length of this dirent
    pub d_reclen: u16,
    /// File type (DT_*)
    pub d_type: u8,
    name: &'a [u8],
}

impl<'a> Dirent64<'a> {
    /// The first record of `bytes`; `None` when it is cut short or its name does not end.
    fn parse(bytes: &'a [u8]) -> Option<Self> {
        let (d_ino, rest) = bytes.split_first_chunk()?;
        let (d_off, rest) = rest.split_first_chunk()?;
        let (d_reclen, _) = rest.split_first_chunk()?;
        let d_reclen = u16::from_ne_bytes(*d_reclen);
        let record = bytes.get(..d_reclen as usize)?;
        let name = record.get(19..)?;
        Some(Self {
            d_ino: u64::from_ne_bytes(*d_ino),
            d_off: i64::from_ne_bytes(*d_off),
            d_reclen,
            d_type: record[18],
            name: &name[..name.iter().position(|b| *b == 0)?],
        })
    }

    /// Get the name of this directory entry.
    pub fn name(&self) -> &'a [u8] {
        self.name
    }

    /// Get the name as a str if valid UTF-8.
    pub fn name_str(&self) -> Option<&'a str> {
        core::str::from_utf8(self.name).ok()
    }
}

/// Get directory entries (getdents64).
///
/// Reads directory entries from an open directory file descriptor
/// into the provided buffer.
///
/// # Arguments
/// * `fd` - File descriptor for an open directory
/// * `buf` - Buffer to receive directory entries
///
/// # Returns
/// * On success: Number of bytes read (0 means end of directory)
/// * On error: Error
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// use libbreenix::io::close;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// let fd = open("/\0", O_RDONLY | O_DIRECTORY)?;
/// let mut buf = [0u8; 1024];
/// loop {
///     let n = getdents64(fd, &mut buf)?;
///     if n == 0 { break; }
///     // Process entries in buf[..n]
/// }
/// close(fd)?;
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn getdents64(fd: Fd, buf: &mut [u8]) -> Result<usize, Error> {
    let ret = unsafe {
        raw::syscall3(
            nr::GETDENTS64,
            fd.raw(),
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
        ) as i64
    };
    Error::from_syscall(ret).map(|n| n as usize)
}

/// Unlink (delete) a file.
///
/// Removes the directory entry for the specified pathname. If this was
/// the last link to the file and no processes have it open, the file
/// is deleted.
///
/// # Arguments
/// * `path` - Path to the file (null-terminated string)
///
/// # Returns
/// * `Ok(())` - File was successfully unlinked
/// * `Err(error)` - Error occurred
///
/// # Errors
/// * `ENOENT` - File does not exist
/// * `EISDIR` - Path refers to a directory (use rmdir instead)
/// * `EACCES` - Permission denied
/// * `EIO` - I/O error
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// unlink("/tmp/myfile.txt\0")?;
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn unlink(path: &str) -> Result<(), Error> {
    let cpath = CPath::new(path)?;
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall1(nr::UNLINK, cpath.as_u64()) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall3(nr::UNLINKAT, AT_FDCWD, cpath.as_u64(), 0) as i64 }
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Iterator over directory entries in a getdents64 buffer.
pub struct DirentIter<'a> {
    buf: &'a [u8],
    offset: usize,
}

impl<'a> DirentIter<'a> {
    /// Create a new iterator over directory entries.
    ///
    /// # Arguments
    /// * `buf` - Buffer containing getdents64 output
    /// * `len` - Number of valid bytes in the buffer
    pub fn new(buf: &'a [u8], len: usize) -> Self {
        Self {
            buf: &buf[..len],
            offset: 0,
        }
    }
}

impl<'a> Iterator for DirentIter<'a> {
    type Item = Dirent64<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let entry = Dirent64::parse(&self.buf[self.offset..])?;
        self.offset += entry.d_reclen as usize;
        Some(entry)
    }
}

/// Create a new directory.
///
/// Creates a new directory with the specified permissions.
///
/// # Arguments
/// * `path` - Path to the directory (null-terminated string)
/// * `mode` - Directory permissions (e.g., 0o755)
///
/// # Returns
/// * `Ok(())` - Directory was successfully created
/// * `Err(error)` - Error occurred
///
/// # Errors
/// * `ENOENT` - Parent directory does not exist
/// * `EEXIST` - Directory already exists
/// * `ENOTDIR` - A component in the path is not a directory
/// * `ENOSPC` - No space left on device
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// mkdir("/tmp/newdir\0", 0o755)?;
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn mkdir(path: &str, mode: u32) -> Result<(), Error> {
    let cpath = CPath::new(path)?;
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall2(nr::MKDIR, cpath.as_u64(), mode as u64) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall3(nr::MKDIRAT, AT_FDCWD, cpath.as_u64(), mode as u64) as i64 }
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Remove an empty directory.
///
/// Removes the specified directory. The directory must be empty
/// (contain only "." and ".." entries).
///
/// # Arguments
/// * `path` - Path to the directory (null-terminated string)
///
/// # Returns
/// * `Ok(())` - Directory was successfully removed
/// * `Err(error)` - Error occurred
///
/// # Errors
/// * `ENOENT` - Directory does not exist
/// * `ENOTDIR` - Path is not a directory
/// * `ENOTEMPTY` - Directory is not empty
/// * `EBUSY` - Directory is being used (e.g., is current directory)
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// rmdir("/tmp/olddir\0")?;
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn rmdir(path: &str) -> Result<(), Error> {
    let cpath = CPath::new(path)?;
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall1(nr::RMDIR, cpath.as_u64()) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall3(nr::UNLINKAT, AT_FDCWD, cpath.as_u64(), AT_REMOVEDIR as u64) as i64 }
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Rename a file or directory.
///
/// Renames oldpath to newpath. If newpath already exists, it will be
/// atomically replaced (if it's a file). Works for both files and
/// directories, including cross-directory moves.
///
/// # Arguments
/// * `oldpath` - Current path (null-terminated string)
/// * `newpath` - New path (null-terminated string)
///
/// # Returns
/// * `Ok(())` - File/directory was successfully renamed
/// * `Err(error)` - Error occurred
///
/// # Errors
/// * `ENOENT` - oldpath does not exist
/// * `EISDIR` - newpath is a directory but oldpath is not
/// * `ENOTDIR` - A component in path is not a directory
/// * `EEXIST` - newpath is a non-empty directory
/// * `EIO` - I/O error
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// rename("/tmp/oldname.txt\0", "/tmp/newname.txt\0")?;
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn rename(oldpath: &str, newpath: &str) -> Result<(), Error> {
    let cold = CPath::new(oldpath)?;
    let cnew = CPath::new(newpath)?;
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall2(nr::RENAME, cold.as_u64(), cnew.as_u64()) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall4(nr::RENAMEAT, AT_FDCWD, cold.as_u64(), AT_FDCWD, cnew.as_u64()) as i64 }
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Create a hard link to a file.
///
/// Creates a new hard link (directory entry) pointing to an existing file.
/// Both paths must be on the same filesystem. Hard links to directories
/// are not allowed.
///
/// # Arguments
/// * `oldpath` - Path to the existing file (null-terminated string)
/// * `newpath` - Path for the new link (null-terminated string)
///
/// # Returns
/// * `Ok(())` - Hard link was successfully created
/// * `Err(error)` - Error occurred
///
/// # Errors
/// * `ENOENT` - oldpath does not exist
/// * `EEXIST` - newpath already exists
/// * `EPERM` - oldpath is a directory
/// * `ENOTDIR` - A component in path is not a directory
/// * `ENOSPC` - No space in target directory
/// * `EIO` - I/O error
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// // Create a hard link to an existing file
/// link("/original.txt\0", "/link_to_original.txt\0")?;
/// // Both paths now refer to the same file (same inode)
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn link(oldpath: &str, newpath: &str) -> Result<(), Error> {
    let cold = CPath::new(oldpath)?;
    let cnew = CPath::new(newpath)?;
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall2(nr::LINK, cold.as_u64(), cnew.as_u64()) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall5(nr::LINKAT, AT_FDCWD, cold.as_u64(), AT_FDCWD, cnew.as_u64(), 0) as i64 }
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Create a symbolic link.
///
/// Creates a new symbolic link at linkpath pointing to target.
/// Unlike hard links, symbolic links can reference directories
/// and paths that don't exist yet.
///
/// # Arguments
/// * `target` - Path the symlink will point to (null-terminated string)
/// * `linkpath` - Path where the symlink will be created (null-terminated string)
///
/// # Returns
/// * `Ok(())` - Symbolic link was successfully created
/// * `Err(error)` - Error occurred
///
/// # Errors
/// * `ENOENT` - A component of linkpath's parent directory does not exist
/// * `EEXIST` - linkpath already exists
/// * `ENOTDIR` - A component in the path is not a directory
/// * `ENOSPC` - No space to create the symlink
/// * `EIO` - I/O error
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// // Create a symlink to an existing file
/// symlink("/etc/passwd\0", "/tmp/passwd_link\0")?;
///
/// // Symlinks can point to paths that don't exist
/// symlink("/nonexistent/path\0", "/tmp/broken_link\0")?;
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn symlink(target: &str, linkpath: &str) -> Result<(), Error> {
    let ctarget = CPath::new(target)?;
    let clink = CPath::new(linkpath)?;
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall2(nr::SYMLINK, ctarget.as_u64(), clink.as_u64()) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall3(nr::SYMLINKAT, ctarget.as_u64(), AT_FDCWD, clink.as_u64()) as i64 }
    };
    Error::from_syscall(ret).map(|_| ())
}

/// Read the target of a symbolic link.
///
/// Reads the contents of the symbolic link (the path it points to)
/// and writes it to the provided buffer. The result is NOT null-terminated.
///
/// # Arguments
/// * `pathname` - Path to the symbolic link (null-terminated string)
/// * `buf` - Buffer to store the symlink target
///
/// # Returns
/// * `Ok(bytes_read)` - Number of bytes written to the buffer
/// * `Err(error)` - Error occurred
///
/// # Errors
/// * `ENOENT` - The symlink does not exist
/// * `EINVAL` - pathname is not a symbolic link
/// * `EFAULT` - Invalid buffer pointer
/// * `EIO` - I/O error
///
/// # Note
/// The buffer is NOT null-terminated. The returned length tells you
/// exactly how many bytes of the target were written.
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// let mut buf = [0u8; 256];
/// let len = readlink("/tmp/mylink\0", &mut buf)?;
/// let target = core::str::from_utf8(&buf[..len]).unwrap();
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn readlink(pathname: &str, buf: &mut [u8]) -> Result<usize, Error> {
    let cpath = CPath::new(pathname)?;
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall3(nr::READLINK, cpath.as_u64(), buf.as_mut_ptr() as u64, buf.len() as u64) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall4(nr::READLINKAT, AT_FDCWD, cpath.as_u64(), buf.as_mut_ptr() as u64, buf.len() as u64) as i64 }
    };
    Error::from_syscall(ret).map(|n| n as usize)
}

/// Create a FIFO (named pipe)
///
/// Creates a special file that provides pipe-like IPC through a filesystem path.
/// FIFOs allow unrelated processes to communicate by opening the same path.
///
/// # Arguments
/// * `pathname` - Path where the FIFO should be created (null-terminated string)
/// * `mode` - Permission bits for the FIFO (e.g., 0o644)
///
/// # Returns
/// * `Ok(())` - FIFO created successfully
/// * `Err(error)` - Error occurred
///
/// # Errors
/// * `EEXIST` - Path already exists
/// * `ENOENT` - Parent directory does not exist
/// * `ENOSPC` - No space left on device
///
/// # Example
/// This example uses the Breenix syscall ABI and is compile-checked only; run it inside Breenix.
///
/// ```rust,no_run
/// use libbreenix::fs::*;
/// # fn main() -> Result<(), libbreenix::error::Error> {
/// // Create a FIFO at /tmp/myfifo
/// mkfifo("/tmp/myfifo\0", 0o644)?;
///
/// // Now other processes can open it for read/write
/// let fd = open("/tmp/myfifo\0", O_RDONLY)?;
/// # Ok(())
/// # }
/// ```
#[inline]
pub fn mkfifo(pathname: &str, mode: u32) -> Result<(), Error> {
    let cpath = CPath::new(pathname)?;
    // mkfifo is implemented via mknod with S_IFIFO mode
    let ret = unsafe {
        #[cfg(target_arch = "x86_64")]
        { raw::syscall3(nr::MKNOD, cpath.as_u64(), (S_IFIFO | (mode & 0o7777)) as u64, 0) as i64 }
        #[cfg(target_arch = "aarch64")]
        { raw::syscall4(nr::MKNODAT, AT_FDCWD, cpath.as_u64(), (S_IFIFO | (mode & 0o7777)) as u64, 0) as i64 }
    };
    Error::from_syscall(ret).map(|_| ())
}

// ============================================================================
// RAII File Wrapper
// ============================================================================

/// RAII file handle. Automatically closes the file descriptor on drop.
pub struct File(OwnedFd);

impl File {
    /// Open a file with the given flags.
    pub fn open(path: &str, flags: u32) -> Result<File, Error> {
        let fd = open(path, flags)?;
        Ok(File(OwnedFd::new(fd)))
    }

    /// Create a new file (O_WRONLY | O_CREAT | O_TRUNC).
    pub fn create(path: &str) -> Result<File, Error> {
        Self::open(path, O_WRONLY | O_CREAT | O_TRUNC)
    }

    /// Get the underlying file descriptor (borrowed, not owned).
    pub fn fd(&self) -> Fd {
        self.0.fd()
    }

    /// Read bytes into buffer. Returns number of bytes read.
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, Error> {
        read(self.0.fd(), buf)
    }

    /// Write bytes from buffer. Returns number of bytes written.
    pub fn write(&self, buf: &[u8]) -> Result<usize, Error> {
        write(self.0.fd(), buf)
    }

    /// Seek to position.
    pub fn seek(&self, offset: i64, whence: i32) -> Result<u64, Error> {
        lseek(self.0.fd(), offset, whence)
    }

    /// Release the fd without closing it.
    pub fn into_raw_fd(self) -> Fd {
        self.0.into_raw()
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use std::vec::Vec;

    #[test]
    fn directory_records_at_any_address_end_where_the_buffer_does() {
        // The first byte puts the record at an odd address.
        let mut bytes = [0u8; 1 + 24 + 24];
        for (start, name) in [(1, b"ab"), (25, b"cd")] {
            bytes[start] = 7;
            bytes[start + 16] = 24;
            bytes[start + 18] = DT_REG;
            bytes[start + 19..start + 21].copy_from_slice(name);
        }
        let names = |b: &[u8]| DirentIter::new(b, b.len()).map(|e| e.name().to_vec()).collect::<Vec<_>>();
        assert_eq!(names(&bytes[1..]), [b"ab", b"cd"]);
        // Cut inside the second record, and a name without its NUL.
        assert_eq!(names(&bytes[1..48]), [b"ab"]);
        bytes[44..].fill(b'x');
        assert_eq!(names(&bytes[1..]), [b"ab"]);
    }
}
