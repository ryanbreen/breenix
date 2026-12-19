//! Keep native filesystem records inside the host backend.
use super::{abi, checked};
use crate::FsStatus;
use std::{
    ffi::{c_char, CString, OsStr},
    io,
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd, BorrowedFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

// statvfs(3) supplies the POSIX sizes. statfs(2) additionally gives
// the native type and two-word ID. See volume_fields and mounted_volumes.
extern "C" {
    #[cfg(not(target_os = "freebsd"))]
    fn statvfs(path: *const c_char, buf: *mut abi::Vfs) -> i32;
    #[cfg(not(target_os = "freebsd"))]
    fn fstatvfs(fd: i32, buf: *mut abi::Vfs) -> i32;
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "statfs$INODE64"
    )]
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "x86_64")),
        link_name = "statfs"
    )]
    fn path_status(path: *const c_char, buf: *mut abi::StatFs) -> i32;
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "fstatfs$INODE64"
    )]
    #[cfg_attr(
        not(all(target_os = "macos", target_arch = "x86_64")),
        link_name = "fstatfs"
    )]
    fn fd_status(fd: i32, buf: *mut abi::StatFs) -> i32;
}

enum Location<'a> {
    Path(CString),
    Fd(BorrowedFd<'a>),
}

pub fn statfs(path: &Path) -> io::Result<FsStatus> {
    Location::Path(CString::new(path.as_os_str().as_bytes())?).status()
}

pub fn fstatfs(fd: BorrowedFd<'_>) -> io::Result<FsStatus> {
    Location::Fd(fd).status()
}

impl Location<'_> {
    #[cfg(target_os = "macos")]
    fn name_limit(&self, reported: u64) -> i64 {
        // statvfs(3) recommends pathconf(2). On /dev getconf NAME_MAX
        // reports 31 while statvfs reports 255. See volume_fields.
        extern "C" {
            fn pathconf(path: *const u8, name: i32) -> i64;
            fn fpathconf(fd: i32, name: i32) -> i64;
        }
        let selector = crate::os::config::PC
            .iter()
            .find(|row| row.0 == "NAME_MAX")
            .and_then(|row| row.2)
            .expect("macOS NAME_MAX selector");
        // SAFETY: pathconf(2) only reads the terminated path, which self keeps
        // alive, and fpathconf(2) takes two integers. Std has no path limits.
        let limit = unsafe {
            match self {
                Self::Path(p) => pathconf(p.as_ptr().cast(), selector),
                Self::Fd(fd) => fpathconf(fd.as_raw_fd(), selector),
            }
        };
        if limit < 0 {
            reported as i64
        } else {
            limit
        }
    }

    fn native(&self) -> io::Result<abi::StatFs> {
        let mut buf = MaybeUninit::zeroed();
        // SAFETY: the call reads the terminated path or a borrowed descriptor
        // and writes one record of the host's layout to the private buffer.
        // Std does not report filesystem status.
        checked(unsafe {
            match self {
                Self::Path(p) => path_status(p.as_ptr(), buf.as_mut_ptr()),
                Self::Fd(fd) => fd_status(fd.as_raw_fd(), buf.as_mut_ptr()),
            }
        })?;
        // SAFETY: StatFs holds only integers and byte arrays, so the zeroed
        // record was valid before the call filled it. Core has no safe
        // zeroed value.
        Ok(unsafe { buf.assume_init() })
    }

    fn status(&self) -> io::Result<FsStatus> {
        let native = self.native()?;
        #[cfg(not(target_os = "freebsd"))]
        let sizes = {
            let mut buf = MaybeUninit::zeroed();
            // SAFETY: the call reads the terminated path or a borrowed
            // descriptor and writes one record of the host's layout to the
            // private buffer. Std does not report filesystem status.
            checked(unsafe {
                match self {
                    Self::Path(p) => statvfs(p.as_ptr(), buf.as_mut_ptr()),
                    Self::Fd(fd) => fstatvfs(fd.as_raw_fd(), buf.as_mut_ptr()),
                }
            })?;
            // SAFETY: Vfs holds only integers, so the zeroed record was valid
            // before the call filled it. Core has no safe zeroed value.
            let sizes: abi::Vfs = unsafe { buf.assume_init() };
            sizes
        };
        #[cfg(target_os = "freebsd")]
        let sizes = &native;
        #[cfg(target_os = "linux")]
        let counts = &sizes;
        #[cfg(not(target_os = "linux"))]
        let counts = &native;
        #[cfg(target_os = "linux")]
        let kind = native.kind;
        #[cfg(not(target_os = "linux"))]
        let kind = i64::from(native.kind);
        #[cfg(target_os = "freebsd")]
        let (available, free_files) = (counts.bavail.max(0) as u64, counts.ffree.max(0) as u64);
        #[cfg(not(target_os = "freebsd"))]
        let (available, free_files) = (counts.bavail, counts.ffree);
        Ok(FsStatus {
            #[cfg(not(target_os = "linux"))]
            f_fstypename: native.name,
            f_type: kind,
            f_fsid: native.fsid,
            f_bsize: sizes.bsize as i64,
            f_frsize: sizes.frsize as i64,
            #[cfg(target_os = "macos")]
            f_namelen: self.name_limit(sizes.namemax),
            #[cfg(not(target_os = "macos"))]
            f_namelen: sizes.namemax as i64,
            f_flags: sizes.flags as i64,
            f_blocks: counts.blocks,
            f_bfree: counts.bfree,
            f_bavail: available,
            f_files: counts.files,
            f_ffree: free_files,
        })
    }
}

#[cfg(not(target_os = "linux"))]
fn field(bytes: &[u8]) -> &OsStr {
    OsStr::from_bytes(bytes.split(|&b| b == 0).next().unwrap())
}

/// Resolve firmlinks and nested mounts using the volume containing the file.
#[cfg(not(target_os = "linux"))]
pub fn mount_target(path: &Path) -> io::Result<std::ffi::OsString> {
    let record = Location::Path(CString::new(path.as_os_str().as_bytes())?).native()?;
    Ok(field(&record.target).to_owned())
}

impl FsStatus {
    /// Native type name, when available without reading the mount table.
    pub fn type_name(&self) -> Option<&OsStr> {
        #[cfg(target_os = "linux")]
        match self.f_type {
            abi::PROC_MAGIC => Some(OsStr::new("proc")),
            abi::TMPFS_MAGIC => Some(OsStr::new("tmpfs")),
            abi::OVERLAY_MAGIC => Some(OsStr::new("overlay")),
            _ => None,
        }
        #[cfg(not(target_os = "linux"))]
        Some(field(&self.f_fstypename))
    }
}

#[cfg(not(target_os = "linux"))]
pub fn mounts() -> io::Result<Vec<crate::Mount>> {
    // getmntinfo(3), mounted_volumes. macOS offers a caller-owned result.
    // FreeBSD reuses static storage, so keep the lock until the copy ends.
    #[cfg(target_os = "freebsd")]
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[cfg(target_os = "freebsd")]
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    extern "C" {
        #[cfg_attr(target_os = "macos", link_name = "getmntinfo_r_np")]
        fn getmntinfo(out: *mut *mut abi::StatFs, flags: i32) -> i32;
        #[cfg(target_os = "macos")]
        fn free(ptr: *mut std::ffi::c_void);
    }
    let mut ptr = std::ptr::null_mut();
    // SAFETY: the call writes one pointer to the exclusive slot. Std does not
    // list mounts.
    let count = unsafe { getmntinfo(&mut ptr, abi::MNT_NOWAIT) };
    if count <= 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a positive count is the number of records the call initialized at
    // ptr. They stay allocated and unchanged until the copy below: macOS
    // returns our own allocation, and FreeBSD's is under LOCK. Core views
    // foreign memory as a slice only through this call.
    let records = unsafe { std::slice::from_raw_parts(ptr, count as usize) };
    let mounts = records
        .iter()
        .map(|m| crate::Mount {
            source: field(&m.source).to_owned(),
            target: field(&m.target).to_owned(),
            kind: field(&m.name).to_owned(),
        })
        .collect();
    // SAFETY: getmntinfo_r_np gave this process the allocation, and the last
    // borrow of it ended with the copy. Std cannot free C memory.
    #[cfg(target_os = "macos")]
    unsafe {
        free(ptr.cast())
    };
    Ok(mounts)
}
