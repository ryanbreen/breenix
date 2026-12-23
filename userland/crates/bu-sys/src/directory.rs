//! Directory entries addressed by descriptor. A rename, or a link put in the
//! place of a path component, cannot redirect an operation on such an entry.
//! Std resolves whole paths, so it has no safe equivalent of these calls.
use libbreenix::fs::{
    Stat, AT_SYMLINK_NOFOLLOW, O_CREAT, O_DIRECTORY, O_EXCL, O_NOFOLLOW, O_NONBLOCK, O_PATH,
    O_WRONLY, W_OK,
};
use libbreenix::syscall::{nr, raw};
use std::{
    ffi::{CString, OsStr, OsString},
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::Path,
};

const AT_FDCWD: i32 = -100;
const AT_REMOVEDIR: u64 = 0x200;
const O_CLOEXEC: u32 = 0x80000;

/// A path relative to an open directory, or to the current one. No call
/// except `is_writable`, `pin_directory`, `open_write`, `open_read(true, _)`,
/// and `open_component(true)` follows a final symbolic link.
#[derive(Clone, Copy)]
pub struct Entry<'a> {
    pub parent: Option<&'a File>,
    pub name: &'a Path,
}

impl Entry<'_> {
    /// The directory number, and a name that stays terminated while held.
    fn parts(&self) -> io::Result<(u64, CString)> {
        let parent = self.parent.map_or(AT_FDCWD, |dir| dir.as_raw_fd());
        let name = CString::new(self.name.as_os_str().as_bytes())?;
        Ok((parent as i64 as u64, name))
    }

    pub fn status(&self) -> io::Result<crate::Status> {
        let (dir, name) = self.parts()?;
        let mut status = Stat::new();
        // SAFETY: the kernel reads the terminated name and writes one Stat to
        // the exclusive record. Both outlive the call. Std has no stat
        // relative to a directory.
        result(unsafe {
            raw::syscall4(
                nr::NEWFSTATAT,
                dir,
                name.as_ptr() as u64,
                &mut status as *mut Stat as u64,
                AT_SYMLINK_NOFOLLOW.into(),
            )
        })?;
        Ok(crate::os::status(status))
    }

    fn open(&self, flags: u32, mode: u32) -> io::Result<File> {
        let (dir, name) = self.parts()?;
        // SAFETY: the kernel only reads the terminated name, which outlives
        // the call. Std has no open relative to a directory.
        let fd = result(unsafe {
            raw::syscall4(
                nr::OPENAT,
                dir,
                name.as_ptr() as u64,
                flags.into(),
                mode.into(),
            )
        })?;
        // SAFETY: the open succeeded, so fd is a new descriptor with no other
        // owner. Std takes ownership of a number only through this call.
        Ok(unsafe { File::from_raw_fd(fd as i32) })
    }

    /// Open a directory for reading its entries and addressing them.
    pub fn open_directory(&self) -> io::Result<File> {
        self.open_dir(O_NOFOLLOW)
    }

    /// Open a directory the caller extracts into. Children inherit it.
    pub fn open_component(&self, follow: bool) -> io::Result<File> {
        let link = if follow { 0 } else { O_NOFOLLOW };
        self.open(O_DIRECTORY | link, 0)
    }

    /// Resolve a supplied pathname normally, without requesting read access.
    pub fn pin_directory(&self) -> io::Result<File> {
        self.open_dir(O_PATH)
    }

    /// Pin a directory component without reading it or following a link.
    pub fn pin_directory_nofollow(&self) -> io::Result<File> {
        self.open_dir(O_PATH | O_NOFOLLOW)
    }

    /// Pin an entry of any type without reading it or following a link.
    pub fn pin_nofollow(&self) -> io::Result<File> {
        self.open(O_PATH | O_NOFOLLOW, 0)
    }

    fn open_dir(&self, mode: u32) -> io::Result<File> {
        self.open(O_DIRECTORY | mode | O_CLOEXEC, 0)
    }

    /// Exclusive creation relative to the parent, including for dangling links.
    pub fn create_new(&self, mode: u32) -> io::Result<File> {
        self.open(O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, mode)
    }

    /// Open relative to the pinned parent without following links or waiting on a FIFO.
    pub fn open_read_nofollow(&self) -> io::Result<File> {
        self.open(O_NOFOLLOW | O_NONBLOCK, 0)
    }

    /// Open for reading without waiting on a FIFO, following a final link
    /// only on request, and accepting only a directory on request.
    pub fn open_read(&self, follow: bool, directory: bool) -> io::Result<File> {
        let link = if follow { 0 } else { O_NOFOLLOW };
        let kind = if directory { O_DIRECTORY } else { 0 };
        self.open(O_NONBLOCK | O_CLOEXEC | link | kind, 0)
    }

    /// Inspect the opened file before truncating. A substituted FIFO must not block.
    pub fn open_write_nofollow(&self) -> io::Result<File> {
        self.open(O_WRONLY | O_NOFOLLOW | O_NONBLOCK, 0)
    }

    /// Open a device or pipe for writing. This follows links, and waits for
    /// the reader of a FIFO.
    pub fn open_write(&self) -> io::Result<File> {
        self.open(O_WRONLY | O_CLOEXEC, 0)
    }

    pub fn is_writable(&self) -> bool {
        self.parts().is_ok_and(|(dir, name)| {
            // SAFETY: the kernel only reads the terminated name, which
            // outlives the call. Std has no access check.
            result(unsafe {
                raw::syscall4(nr::FACCESSAT, dir, name.as_ptr() as u64, W_OK.into(), 0)
            })
            .is_ok()
        })
    }

    /// Remove an empty directory, or any other kind of entry.
    pub fn remove(&self, directory: bool) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        let flags = if directory { AT_REMOVEDIR } else { 0 };
        // SAFETY: the kernel only reads the terminated name, which outlives
        // the call. Std has no removal relative to a directory.
        done(unsafe { raw::syscall3(nr::UNLINKAT, dir, name.as_ptr() as u64, flags) })
    }

    pub fn create_directory(&self, mode: u32) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        // SAFETY: the kernel only reads the terminated name, which outlives
        // the call. Std has no mkdir relative to a directory.
        done(unsafe { raw::syscall3(nr::MKDIRAT, dir, name.as_ptr() as u64, mode.into()) })
    }

    /// Create a special node. Permissions are subject to the umask.
    pub fn make_node(&self, mode: u32, device: u64) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        // SAFETY: the kernel only reads the terminated name, which outlives
        // the call. Std cannot create special nodes.
        done(unsafe {
            raw::syscall4(
                nr::MKNODAT,
                dir,
                name.as_ptr() as u64,
                mode.into(),
                device,
            )
        })
    }

    /// Create a symbolic link that stores `target` verbatim.
    pub fn symlink(&self, target: &OsStr) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        let target = CString::new(target.as_bytes())?;
        // SAFETY: the kernel only reads the two terminated strings, which
        // outlive the call. Std has no symlink relative to a directory.
        done(unsafe {
            raw::syscall3(
                nr::SYMLINKAT,
                target.as_ptr() as u64,
                dir,
                name.as_ptr() as u64,
            )
        })
    }

    /// The target of a symbolic link, cut off after `limit` bytes.
    pub fn read_link(&self, limit: usize) -> io::Result<Vec<u8>> {
        let (dir, name) = self.parts()?;
        let mut target = vec![0; limit];
        // SAFETY: the kernel reads the terminated name and writes at most
        // target.len() bytes to that private buffer. Both outlive the call.
        // Std has no readlink relative to a directory.
        let len = result(unsafe {
            raw::syscall4(
                nr::READLINKAT,
                dir,
                name.as_ptr() as u64,
                target.as_mut_ptr() as u64,
                target.len() as u64,
            )
        })?;
        target.truncate(len as usize);
        Ok(target)
    }

    /// Give this entry, not the target of a link, a second name.
    pub fn link_to(&self, new: &Entry<'_>) -> io::Result<()> {
        let ((from, old), (to, name)) = (self.parts()?, new.parts()?);
        // SAFETY: the kernel only reads the two terminated names, which
        // outlive the call. Std has no link relative to a directory.
        done(unsafe {
            raw::syscall5(
                nr::LINKAT,
                from,
                old.as_ptr() as u64,
                to,
                name.as_ptr() as u64,
                0,
            )
        })
    }

    pub fn rename(&self, new: &Entry<'_>) -> io::Result<()> {
        let ((from, old), (to, name)) = (self.parts()?, new.parts()?);
        // SAFETY: the kernel only reads the two terminated names, which
        // outlive the call. Std has no rename relative to a directory.
        done(unsafe {
            raw::syscall4(
                nr::RENAMEAT,
                from,
                old.as_ptr() as u64,
                to,
                name.as_ptr() as u64,
            )
        })
    }

    /// Move a finished file to its final name, replacing one only on request.
    pub fn publish(&self, new: &Entry<'_>, replace: bool) -> io::Result<()> {
        const RENAME_NOREPLACE: u64 = 1;
        let ((from, old), (to, name)) = (self.parts()?, new.parts()?);
        // SAFETY: the kernel only reads the two terminated names, which
        // outlive the call. Std has no rename that refuses to replace.
        done(unsafe {
            raw::syscall5(
                nr::RENAMEAT2,
                from,
                old.as_ptr() as u64,
                to,
                name.as_ptr() as u64,
                if replace { 0 } else { RENAME_NOREPLACE },
            )
        })
    }

    pub fn set_owner_nofollow(&self, uid: u32, gid: u32) -> io::Result<()> {
        let (dir, name) = self.parts()?;
        // SAFETY: the kernel only reads the terminated name, which outlives
        // the call. Std has no chown relative to a directory.
        done(unsafe {
            raw::syscall5(
                nr::FCHOWNAT,
                dir,
                name.as_ptr() as u64,
                uid.into(),
                gid.into(),
                AT_SYMLINK_NOFOLLOW.into(),
            )
        })
    }
}

fn result(value: u64) -> io::Result<u64> {
    match value as i64 {
        error @ ..=-1 => Err(io::Error::from_raw_os_error(-error as i32)),
        _ => Ok(value),
    }
}
fn done(value: u64) -> io::Result<()> {
    result(value).map(|_| ())
}

/// The remaining names in an open directory, without dot and dot-dot.
pub fn directory_names(dir: &File) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    let mut buffer = vec![0u8; 32768];
    loop {
        // SAFETY: the kernel writes at most buffer.len() bytes to that
        // private buffer. Std reads a directory only by path.
        let len = result(unsafe {
            raw::syscall3(
                nr::GETDENTS64,
                dir.as_raw_fd() as u64,
                buffer.as_mut_ptr() as u64,
                buffer.len() as u64,
            )
        })?;
        if len == 0 {
            return Ok(names);
        }
        let mut records = &buffer[..len as usize];
        while !records.is_empty() {
            let (name, rest) = record(records).ok_or(io::ErrorKind::InvalidData)?;
            if name != b"." && name != b".." {
                names.push(OsStr::from_bytes(name).to_owned());
            }
            records = rest;
        }
    }
}

/// Split one linux_dirent64: two u64s, a u16 record length, a type byte, and
/// the NUL-terminated name.
fn record(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let len = u16::from_ne_bytes([*bytes.get(16)?, *bytes.get(17)?]) as usize;
    let field = bytes.get(19..len)?;
    let end = field.iter().position(|&b| b == 0)?;
    Some((&field[..end], &bytes[len..]))
}
