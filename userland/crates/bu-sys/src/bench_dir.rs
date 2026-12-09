//! Directory traversal for the benchmark's own tree of directories and files.
use std::io;
use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "breenix"))]
mod linux_abi {
    use crate::bench::syscall_result;
    use libbreenix::fs::O_DIRECTORY;
    use libbreenix::syscall::{nr, raw};
    use std::ffi::CString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    const AT_FDCWD: u64 = -100i64 as u64;
    const AT_REMOVEDIR: u64 = 0x200;
    const DT_DIR: u8 = 4;
    const DT_REG: u8 = 8;

    pub(super) fn visit(path: &Path, remove: bool) -> io::Result<usize> {
        let name = CString::new(path.as_os_str().as_bytes())?;
        visit_at(AT_FDCWD, name.as_bytes_with_nul(), remove)
    }

    fn visit_at(parent: u64, name: &[u8], remove: bool) -> io::Result<usize> {
        // SAFETY: name is NUL-terminated and this open only reads the name.
        let fd = syscall_result(unsafe {
            raw::syscall4(
                nr::OPENAT,
                parent,
                name.as_ptr() as u64,
                O_DIRECTORY.into(),
                0,
            )
        })?;
        let result = entries(fd, remove);
        // SAFETY: This call owns the open directory descriptor.
        let closed = syscall_result(unsafe { raw::syscall1(nr::CLOSE, fd) });
        let count = result?;
        closed?;
        if remove {
            unlink_at(parent, name, AT_REMOVEDIR)?;
        }
        Ok(count)
    }

    fn unlink_at(parent: u64, name: &[u8], flags: u64) -> io::Result<()> {
        // SAFETY: name is NUL-terminated in the current directory record.
        syscall_result(unsafe {
            raw::syscall3(nr::UNLINKAT, parent, name.as_ptr() as u64, flags)
        })?;
        Ok(())
    }

    fn entries(fd: u64, remove: bool) -> io::Result<usize> {
        // Each fixture directory (at most 100 files) fits in this buffer.
        // Teardown reads that batch before unlinking any of its entries.
        let mut buffer = [0u8; 8192];
        let mut count = 0;
        loop {
            // SAFETY: buffer is writable throughout the syscall.
            let len = syscall_result(unsafe {
                raw::syscall3(
                    nr::GETDENTS64,
                    fd,
                    buffer.as_mut_ptr() as u64,
                    buffer.len() as u64,
                )
            })? as usize;
            if len == 0 {
                return Ok(count);
            }
            let mut records = buffer.get(..len).ok_or_else(bad_record)?;
            while !records.is_empty() {
                // linux_dirent64 has two u64s, a u16 length, a byte type,
                // then the NUL-terminated name and padding.
                if records.len() < 20 {
                    return Err(bad_record());
                }
                let len = u16::from_ne_bytes([records[16], records[17]]) as usize;
                if !(20..=records.len()).contains(&len) {
                    return Err(bad_record());
                }
                let kind = records[18];
                let field = &records[19..len];
                let end = field
                    .iter()
                    .position(|&byte| byte == 0)
                    .ok_or_else(bad_record)?;
                let name = &field[..=end];
                records = &records[len..];
                if name == b".\0" || name == b"..\0" {
                    continue;
                }
                match kind {
                    DT_DIR => count += visit_at(fd, name, remove)?,
                    DT_REG => {
                        if remove {
                            unlink_at(fd, name, 0)?;
                        }
                        count += 1;
                    }
                    _ => {
                        return Err(io::Error::other(
                            "unexpected entry type in the walk fixture",
                        ))
                    }
                }
            }
        }
    }

    fn bad_record() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid getdents64 record in the walk fixture",
        )
    }
}

pub fn visit(path: &Path, remove: bool) -> io::Result<usize> {
    #[cfg(any(target_os = "linux", target_os = "breenix"))]
    return linux_abi::visit(path, remove);

    #[cfg(not(any(target_os = "linux", target_os = "breenix")))]
    {
        use std::fs;

        let mut count = 0;
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                count += visit(&entry.path(), remove)?;
            } else {
                if remove {
                    fs::remove_file(entry.path())?;
                }
                count += 1;
            }
        }
        if remove {
            fs::remove_dir(path)?;
        }
        Ok(count)
    }
}
