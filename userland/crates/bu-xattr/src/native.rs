//! Byte-oriented attribute access for a file name or a pinned restore target.
use super::*;
use std::fs::File;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use bu_sys::xattr::path::{get, list, remove, set};
#[cfg(not(target_os = "breenix"))]
pub use bu_sys::xattr::set as set_fd;

// Named, not a glob: `use super::*` above also brings the crate's private `get` and `set`
// commands, and two glob imports of one name are ambiguous.
#[cfg(target_os = "breenix")]
pub use guest::{get, list, remove, set, set_fd};
#[cfg(target_os = "breenix")]
mod guest {
    use super::*;
    use libbreenix::{error::Error, fs, types::Fd};
    use std::os::fd::AsRawFd;

    fn error(Error::Os(errno): Error) -> io::Error {
        io::Error::from_raw_os_error(errno as i32)
    }
    pub fn get(path: &Path, no_follow: bool, name: &[u8], buf: &mut [u8]) -> io::Result<usize> {
        let path = path.as_os_str().as_bytes();
        if no_follow {
            fs::lgetxattr(path, name, buf)
        } else {
            fs::getxattr(path, name, buf)
        }
        .map_err(error)
    }
    pub fn list(path: &Path, no_follow: bool, buf: &mut [u8]) -> io::Result<usize> {
        let path = path.as_os_str().as_bytes();
        if no_follow {
            fs::llistxattr(path, buf)
        } else {
            fs::listxattr(path, buf)
        }
        .map_err(error)
    }
    pub fn set(path: &Path, no_follow: bool, name: &[u8], value: &[u8]) -> io::Result<()> {
        let path = path.as_os_str().as_bytes();
        if no_follow {
            fs::lsetxattr(path, name, value, 0)
        } else {
            fs::setxattr(path, name, value, 0)
        }
        .map_err(error)
    }
    pub fn remove(path: &Path, no_follow: bool, name: &[u8]) -> io::Result<()> {
        let path = path.as_os_str().as_bytes();
        if no_follow {
            fs::lremovexattr(path, name)
        } else {
            fs::removexattr(path, name)
        }
        .map_err(error)
    }
    pub fn set_fd(file: &File, name: &[u8], value: &[u8]) -> io::Result<()> {
        fs::fsetxattr(Fd::from_raw(file.as_raw_fd() as u64), name, value, 0).map_err(error)
    }
}

#[cfg(target_os = "freebsd")]
pub use bsd::{get, list, remove, set};
#[cfg(target_os = "freebsd")]
mod bsd {
    use super::*;
    fn open(path: &Path, no_follow: bool) -> io::Result<File> {
        if no_follow {
            bu_sys::Entry {
                parent: None,
                name: path,
            }
            .open_read_nofollow()
        } else {
            File::open(path)
        }
    }
    pub fn get(path: &Path, no_follow: bool, name: &[u8], buf: &mut [u8]) -> io::Result<usize> {
        bu_sys::xattr::get(&open(path, no_follow)?, name, buf)
    }
    pub fn list(path: &Path, no_follow: bool, buf: &mut [u8]) -> io::Result<usize> {
        bu_sys::xattr::list(&open(path, no_follow)?, buf)
    }
    pub fn set(path: &Path, no_follow: bool, name: &[u8], value: &[u8]) -> io::Result<()> {
        set_fd(&open(path, no_follow)?, name, value)
    }
    pub fn remove(path: &Path, no_follow: bool, name: &[u8]) -> io::Result<()> {
        bu_sys::xattr::remove(&open(path, no_follow)?, name)
    }
}

/// Pin each component before examining the next. Never reopen a validated
/// path by name, since a symlink could have replaced one of its parents.
pub fn physical_set(path: &Path, name: &[u8], value: &[u8]) -> io::Result<()> {
    let mut parent: Option<File> = None;
    let mut parts = path.components().peekable();
    while let Some(part) = parts.next() {
        let entry = bu_sys::Entry {
            parent: parent.as_ref(),
            name: Path::new(part.as_os_str()),
        };
        if parts.peek().is_none() {
            return set_fd(&entry.open_read_nofollow()?, name, value);
        }
        parent = Some(entry.pin_directory_nofollow()?);
    }
    Err(io::ErrorKind::InvalidInput.into())
}
