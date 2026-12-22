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

/// A signal disposition: the default, `SIG_IGN`, or a handler. Safe code
/// cannot make one from a number, so it cannot install a stray address.
///
/// A handler interrupts arbitrary code, and safe Rust cannot check that it
/// makes only async-signal-safe calls. So handlers belong to this crate, and
/// safe code cannot install one of its own:
///
/// ```compile_fail,E0599
/// extern "C" fn allocate(_: i32) {
///     drop(vec![0; 64]);
/// }
/// bu_sys::signal::Sigaction::new(allocate);
/// ```
///
/// It remembers whether the code takes three arguments, so `Sigaction::flags`
/// does not hold `SA_SIGINFO`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Handler {
    address: u64,
    siginfo: bool,
}
impl Handler {
    /// `SIG_DFL` or `SIG_IGN`.
    pub(crate) const fn named(address: u64) -> Self {
        Self {
            address,
            siginfo: false,
        }
    }
    pub(crate) fn call(handler: extern "C" fn(i32)) -> Self {
        Self::named(handler as *const () as u64)
    }
    /// A handler that also gets the signal's siginfo_t and context.
    pub(crate) fn call_with_info(handler: extern "C" fn(i32, *const i32, *const ())) -> Self {
        Self {
            siginfo: true,
            ..Self::named(handler as *const () as u64)
        }
    }
    /// Split an action read from the system into its handler and other flags.
    pub(crate) fn from_system(address: u64, flags: u64) -> (Self, u64) {
        let code = ![os::SIG_DFL, os::SIG_IGN].contains(&address);
        let siginfo = code && flags & os::SA_SIGINFO != 0;
        (Self { address, siginfo }, flags & !os::SA_SIGINFO)
    }
    /// The address and the complete flags to install.
    pub(crate) fn to_system(self, flags: u64) -> std::io::Result<(u64, u64)> {
        if flags & os::SA_SIGINFO != 0 {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        let siginfo = if self.siginfo { os::SA_SIGINFO } else { 0 };
        Ok((self.address, flags | siginfo))
    }
}

/// Child CPU time in seconds and microseconds, peak RSS in KiB, and the
/// other counters, in getrusage(2) order.
#[derive(Default)]
#[repr(C)]
pub struct Usage<T = [i64; 2]> {
    pub user: T,
    pub system: T,
    pub maxrss: i64,
    pub ixrss: i64,
    pub idrss: i64,
    pub isrss: i64,
    pub minflt: i64,
    pub majflt: i64,
    pub nswap: i64,
    pub inblock: i64,
    pub oublock: i64,
    pub msgsnd: i64,
    pub msgrcv: i64,
    pub nsignals: i64,
    pub nvcsw: i64,
    pub nivcsw: i64,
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
    /// open(2) O_PATH: resolve the path and hold the file it names without
    /// opening the file itself, so a device's driver is not asked to open.
    #[cfg(any(target_os = "linux", target_os = "breenix"))]
    pub const PATH: u32 = os::fs::O_PATH;
    /// Without O_CREAT, open(2) gives O_EXCL a meaning only for block
    /// devices: refuse the open while the device is in use (mounted).
    pub const EXCL: u32 = os::fs::O_EXCL;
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
