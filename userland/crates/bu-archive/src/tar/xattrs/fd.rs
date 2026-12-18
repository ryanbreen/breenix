//! Descriptor-only listxattr(2), getxattr(2), setxattr(2), and removexattr(2).
//! A zero flags argument creates or replaces the value.
use super::*;
use std::os::fd::AsRawFd;

#[cfg(all(test, not(target_os = "breenix")))]
#[test]
fn archive_attributes() -> Result<()> {
    let path = std::env::temp_dir().join(format!("tar-attrs-{}", std::process::id()));
    let file = File::create_new(&path)?;
    std::fs::remove_file(path)?;
    let name = b"user.test";
    set(&file, name, b"val\0ue")?;
    let mut buf = [0; 1024];
    let n = list(&file, &mut buf)?;
    assert!(buf[..n].split(|&c| c == 0).any(|v| v == name));
    let n = get(&file, name, &mut buf)?;
    assert_eq!(&buf[..n], b"val\0ue");
    remove(&file, name)?;
    assert!(get(&file, name, &mut buf).is_err());
    Ok(())
}

#[cfg(all(test, target_os = "freebsd"))]
#[test]
fn descriptor_attributes() -> Result<()> {
    let path = std::env::temp_dir().join(format!("attr-{}", std::process::id()));
    let file = File::create_new(&path)?;
    let name = b"user.sample";
    set(&file, name, b"bytes")?;
    let out = std::process::Command::new("/usr/sbin/getextattr")
        .args(["-q", "user", "sample"])
        .arg(&path)
        .output()?;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout.trim_ascii(), b"bytes");
    std::fs::remove_file(path)?;
    let mut buf = [0; 64];
    assert_eq!(list(&file, &mut buf)?, 12);
    assert_eq!(&buf[..12], b"user.sample\0");
    set(&file, name, b"\xff\0")?;
    assert_eq!(get(&file, name, &mut buf)?, 2);
    assert_eq!(&buf[..2], b"\xff\0");
    remove(&file, name)?;
    assert_eq!(list(&file, &mut buf)?, 0);
    Ok(())
}

#[cfg(target_os = "breenix")]
mod native {
    use super::*;
    use libbreenix::{error::Error, fs, types::Fd};

    fn error(Error::Os(errno): Error) -> io::Error {
        io::Error::from_raw_os_error(errno as i32)
    }

    pub fn list(file: &File, names: &mut [u8]) -> Result<usize> {
        fs::flistxattr(Fd::from_raw(file.as_raw_fd() as u64), names).map_err(error)
    }

    pub fn get(file: &File, name: &[u8], value: &mut [u8]) -> Result<usize> {
        fs::fgetxattr(Fd::from_raw(file.as_raw_fd() as u64), name, value).map_err(error)
    }

    pub fn set(file: &File, name: &[u8], value: &[u8]) -> Result<()> {
        fs::fsetxattr(Fd::from_raw(file.as_raw_fd() as u64), name, value, 0).map_err(error)
    }

    pub fn remove(file: &File, name: &[u8]) -> Result<()> {
        fs::fremovexattr(Fd::from_raw(file.as_raw_fd() as u64), name).map_err(error)
    }
}

#[cfg(target_os = "freebsd")]
#[path = "freebsd.rs"]
mod native;

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod native {
    use super::*;
    use std::ffi::{c_char, CString};

    // Darwin's xattr(2) interfaces add options and a resource fork position.
    extern "C" {
        fn flistxattr(
            fd: i32,
            buf: *mut u8,
            size: usize,
            #[cfg(target_os = "macos")] options: i32,
        ) -> isize;
        fn fgetxattr(
            fd: i32,
            name: *const c_char,
            buf: *mut u8,
            size: usize,
            #[cfg(target_os = "macos")] position: u32,
            #[cfg(target_os = "macos")] options: i32,
        ) -> isize;
        fn fsetxattr(
            fd: i32,
            name: *const c_char,
            buf: *const u8,
            size: usize,
            #[cfg(target_os = "macos")] position: u32,
            flags: i32,
        ) -> i32;
        fn fremovexattr(
            fd: i32,
            name: *const c_char,
            #[cfg(target_os = "macos")] options: i32,
        ) -> i32;
    }

    fn count(n: isize) -> Result<usize> {
        usize::try_from(n).map_err(|_| io::Error::last_os_error())
    }

    pub fn list(file: &File, names: &mut [u8]) -> Result<usize> {
        // SAFETY: the live descriptor and writable slice span the call.
        count(unsafe {
            flistxattr(
                file.as_raw_fd(),
                names.as_mut_ptr(),
                names.len(),
                #[cfg(target_os = "macos")]
                0,
            )
        })
    }

    pub fn get(file: &File, name: &[u8], value: &mut [u8]) -> Result<usize> {
        let name = CString::new(name)?;
        // SAFETY: terminated name, live fd, and the exact writable extent.
        count(unsafe {
            fgetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_mut_ptr(),
                value.len(),
                #[cfg(target_os = "macos")]
                0,
                #[cfg(target_os = "macos")]
                0,
            )
        })
    }

    pub fn set(file: &File, name: &[u8], value: &[u8]) -> Result<()> {
        let name = CString::new(name)?;
        // SAFETY: the name is terminated and the input remains live for its stated size.
        count(unsafe {
            fsetxattr(
                file.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr(),
                value.len(),
                #[cfg(target_os = "macos")]
                0,
                0,
            )
        } as isize)
        .map(|_| ())
    }

    pub fn remove(file: &File, name: &[u8]) -> Result<()> {
        let name = CString::new(name)?;
        // SAFETY: the descriptor and terminated name remain live through the call.
        count(unsafe {
            fremovexattr(
                file.as_raw_fd(),
                name.as_ptr(),
                #[cfg(target_os = "macos")]
                0,
            )
        } as isize)
        .map(|_| ())
    }
}

pub(super) use native::{get, remove, set};

pub(super) fn list(file: &File, names: &mut [u8]) -> Result<usize> {
    match native::list(file, names) {
        // The VFS default reports EOPNOTSUPP for the entire filesystem.
        // Leave permission failures and errors reading individual values intact.
        #[cfg(target_os = "breenix")]
        Err(e) if e.raw_os_error() == Some(libbreenix::Errno::EOPNOTSUPP as i32) => Ok(0),
        #[cfg(not(target_os = "breenix"))]
        Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(0),
        result => result,
    }
}
