//! Values used by commands. Only the backend handles C layouts and padding.
use crate::os;

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct Timespec {
    pub tv_sec: i64,
    pub tv_nsec: i64,
}

impl Timespec {
    pub const fn new() -> Self {
        Self {
            tv_sec: 0,
            tv_nsec: 0,
        }
    }
    pub fn as_nanos(&self) -> i128 {
        i128::from(self.tv_sec) * 1_000_000_000 + i128::from(self.tv_nsec)
    }
    pub fn as_micros(&self) -> i64 {
        self.tv_sec * 1_000_000 + self.tv_nsec / 1_000
    }
    pub fn as_millis(&self) -> i64 {
        self.tv_sec * 1_000 + self.tv_nsec / 1_000_000
    }
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct Status {
    pub st_dev: u64,
    pub st_ino: u64,
    pub st_nlink: u64,
    pub st_mode: u32,
    pub st_uid: u32,
    pub st_gid: u32,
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
}

impl Status {
    pub const fn new() -> Self {
        Self {
            st_dev: 0,
            st_ino: 0,
            st_nlink: 0,
            st_mode: 0,
            st_uid: 0,
            st_gid: 0,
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
        }
    }
    pub fn is_file(&self) -> bool {
        self.st_mode & os::fs::S_IFMT == os::fs::S_IFREG
    }
    pub fn is_dir(&self) -> bool {
        self.st_mode & os::fs::S_IFMT == os::fs::S_IFDIR
    }
    pub fn is_symlink(&self) -> bool {
        self.st_mode & os::fs::S_IFMT == os::fs::S_IFLNK
    }
}

#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub struct FsStatus {
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    pub f_fstypename: [u8; 16],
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
}

pub struct OpenFlags;
impl OpenFlags {
    #[cfg(target_os = "linux")]
    pub const NOATIME: u32 = os::abi::O_NOATIME;
    pub const DIRECTORY: u32 = os::fs::O_DIRECTORY;
    pub const NOFOLLOW: u32 = os::fs::O_NOFOLLOW;
    pub const NONBLOCK: u32 = os::fs::O_NONBLOCK;
}
pub struct Access;
impl Access {
    pub const READ: u32 = os::fs::R_OK;
    pub const WRITE: u32 = os::fs::W_OK;
    pub const EXECUTE: u32 = os::fs::X_OK;
}

pub const S_IFMT: u32 = os::fs::S_IFMT;
pub const S_IFDIR: u32 = os::fs::S_IFDIR;
pub const S_IFREG: u32 = os::fs::S_IFREG;
pub const S_IFLNK: u32 = os::fs::S_IFLNK;
pub const S_IFSOCK: u32 = os::fs::S_IFSOCK;
pub const S_IFBLK: u32 = os::fs::S_IFBLK;
pub const S_IFCHR: u32 = os::fs::S_IFCHR;
pub const S_IFIFO: u32 = os::fs::S_IFIFO;
