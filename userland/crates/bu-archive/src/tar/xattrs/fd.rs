//! Descriptor-only listxattr(2), getxattr(2), setxattr(2), and removexattr(2).
//! A zero flags argument creates or replaces the value.
use super::*;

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
    use std::os::fd::AsRawFd;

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

#[cfg(not(target_os = "breenix"))]
use bu_sys::xattr as native;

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
