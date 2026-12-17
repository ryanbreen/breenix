//! Conversion boundary for the existing Breenix calls.
use crate::Termios;
#[cfg(target_os = "breenix")]
use crate::{FsStatus, Status, Timespec};
#[cfg(target_os = "breenix")]
pub(crate) use libbreenix::fs;
#[cfg(target_os = "breenix")]
use libbreenix::types::Timespec as NativeTime;
pub(crate) use libbreenix::{signal, termios as tty};

// The guest runner's terminal records use the existing TCGETS encoding.
impl From<Termios> for tty::IoctlTermios {
    fn from(value: Termios) -> Self {
        native_attributes(&value).into()
    }
}

impl From<tty::IoctlTermios> for Termios {
    fn from(value: tty::IoctlTermios) -> Self {
        attributes(value.into())
    }
}
#[cfg(target_os = "breenix")]
pub(crate) fn status(s: fs::Stat) -> Status {
    // The ARM64 record has narrower nlink and blksize fields.
    #[cfg(target_arch = "aarch64")]
    let (st_nlink, st_blksize) = (u64::from(s.st_nlink), i64::from(s.st_blksize));
    #[cfg(target_arch = "x86_64")]
    let (st_nlink, st_blksize) = (s.st_nlink, s.st_blksize);
    Status {
        st_dev: s.st_dev,
        st_ino: s.st_ino,
        st_nlink,
        st_mode: s.st_mode,
        st_uid: s.st_uid,
        st_gid: s.st_gid,
        st_rdev: s.st_rdev,
        st_size: s.st_size,
        st_blksize,
        st_blocks: s.st_blocks,
        st_atime: s.st_atime,
        st_atime_nsec: s.st_atime_nsec,
        st_mtime: s.st_mtime,
        st_mtime_nsec: s.st_mtime_nsec,
        st_ctime: s.st_ctime,
        st_ctime_nsec: s.st_ctime_nsec,
    }
}

#[cfg(target_os = "breenix")]
pub(crate) fn filesystem(s: fs::Statfs) -> FsStatus {
    FsStatus {
        f_type: s.f_type,
        f_bsize: s.f_bsize,
        f_blocks: s.f_blocks,
        f_bfree: s.f_bfree,
        f_bavail: s.f_bavail,
        f_files: s.f_files,
        f_ffree: s.f_ffree,
        f_fsid: s.f_fsid,
        f_namelen: s.f_namelen,
        f_frsize: s.f_frsize,
        f_flags: s.f_flags,
    }
}

#[cfg(target_os = "breenix")]
pub(crate) fn timestamp(t: NativeTime) -> Timespec {
    Timespec {
        tv_sec: t.tv_sec,
        tv_nsec: t.tv_nsec,
    }
}
#[cfg(target_os = "breenix")]
pub(crate) fn native_time(t: Timespec) -> NativeTime {
    NativeTime {
        tv_sec: t.tv_sec,
        tv_nsec: t.tv_nsec,
    }
}

pub(crate) fn attributes(t: tty::Termios) -> Termios {
    Termios {
        c_iflag: t.c_iflag,
        c_oflag: t.c_oflag,
        c_cflag: t.c_cflag,
        c_lflag: t.c_lflag,
        c_line: t.c_line,
        c_cc: t.c_cc,
        c_ispeed: t.c_ispeed,
        c_ospeed: t.c_ospeed,
    }
}
pub(crate) fn native_attributes(t: &Termios) -> tty::Termios {
    tty::Termios {
        c_iflag: t.c_iflag,
        c_oflag: t.c_oflag,
        c_cflag: t.c_cflag,
        c_lflag: t.c_lflag,
        c_line: t.c_line,
        c_cc: t.c_cc,
        c_ispeed: t.c_ispeed,
        c_ospeed: t.c_ospeed,
    }
}

#[cfg(target_os = "breenix")]
pub(crate) const AT_SYMLINK_NOFOLLOW: i32 = fs::AT_SYMLINK_NOFOLLOW as i32;
#[cfg(target_os = "breenix")]
pub(crate) const F_GETFD: i32 = libbreenix::io::fcntl_cmd::F_GETFD;
#[cfg(target_os = "breenix")]
pub(crate) const EBADF: i32 = libbreenix::errno::Errno::EBADF as i32;
#[cfg(target_os = "breenix")]
pub(crate) const F_GETFL: i32 = 3;
#[cfg(target_os = "breenix")]
pub(crate) const F_SETFL: i32 = 4;
#[cfg(target_os = "breenix")]
pub(crate) const ESRCH: i32 = 3;
#[cfg(target_os = "breenix")]
pub(crate) const LOCK_EX: i32 = 2;
#[cfg(target_os = "breenix")]
pub(crate) const LOCK_NB: i32 = 4;
