//! A pipe reader passed to the next child as a file operand.
use std::{
    ffi::{OsStr, OsString},
    io,
    os::fd::{AsRawFd, OwnedFd},
    path::Path,
};

/// The operand name and the descriptor the next child must inherit.
/// Keep it alive through spawn, then drop it before feeding the pipe.
pub struct PipeOperand {
    path: OsString,
    _held: OwnedFd,
}

impl PipeOperand {
    pub fn path(&self) -> &Path {
        Path::new(&self.path)
    }
}

impl AsRef<OsStr> for PipeOperand {
    fn as_ref(&self) -> &OsStr {
        &self.path
    }
}

/// The name of an open descriptor, if the host provides one.
pub fn descriptor_path(fd: i32) -> Option<String> {
    #[cfg(target_os = "breenix")]
    let path = format!("/proc/self/fd/{fd}");
    #[cfg(not(target_os = "breenix"))]
    let path = format!("/dev/fd/{fd}");
    // FreeBSD fd(4): without fdescfs(4) mounted on /dev/fd, devfs(4)
    // provides only descriptors 0 to 2.
    if cfg!(target_os = "freebsd") && !Path::new(&path).exists() {
        return None;
    }
    Some(path)
}

/// Make a pipe reader available as a file operand in the next child.
/// The operand is the descriptor's name. On FreeBSD without one, it is
/// a named pipe in a private directory, fed from the pipe by a thread.
pub fn inherit_pipe(reader: io::PipeReader) -> io::Result<PipeOperand> {
    let fd = reader.as_raw_fd();
    match descriptor_path(fd) {
        Some(path) => {
            crate::launch::inherit(fd, false)?;
            Ok(PipeOperand {
                path: path.into(),
                _held: reader.into(),
            })
        }
        #[cfg(target_os = "freebsd")]
        None => fifo::bridge(reader),
        #[cfg(not(target_os = "freebsd"))]
        None => unreachable!("only FreeBSD omits descriptor names"),
    }
}

#[cfg(target_os = "freebsd")]
mod fifo {
    use super::PipeOperand;
    use std::{
        fs::{self, DirBuilder, File},
        io,
        os::{
            fd::AsRawFd,
            unix::fs::{DirBuilderExt, PermissionsExt},
        },
        path::{Path, PathBuf},
        sync::{
            atomic::{AtomicBool, AtomicU32, Ordering},
            Arc,
        },
        thread,
    };

    fn private_directory() -> io::Result<PathBuf> {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let base = std::env::temp_dir();
        let mut attempts = 0;
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = base.join(format!("bu-pipe-{}-{n}", std::process::id()));
            // mkdir(2) fails on an existing name, including a symbolic link.
            match DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => {
                    // chmod(2) sets the mode the umask may have reduced.
                    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
                    return Ok(dir);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempts < 64 => {
                    attempts += 1
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn remove(fifo: &Path) {
        let _ = fs::remove_file(fifo);
        if let Some(dir) = fifo.parent() {
            let _ = fs::remove_dir(dir);
        }
    }

    /// Release the writer thread from open when the child is gone without
    /// opening the operand. A blocking read-only open pairs with the
    /// waiting writer. After the writer removes the name it fails with ENOENT.
    fn release(gone: &AtomicBool, fifo: &Path) {
        gone.store(true, Ordering::Release);
        let _ = File::open(fifo);
    }

    /// Copy the pipe into a named pipe that the child opens by name.
    pub(super) fn bridge(mut reader: io::PipeReader) -> io::Result<PipeOperand> {
        let fifo = private_directory()?.join("pipe");
        // mkfifo(2), through make_node.
        if let Err(e) = crate::make_node(&fifo, crate::S_IFIFO | 0o600, 0) {
            remove(&fifo);
            return Err(e);
        }
        let gone = Arc::new(AtomicBool::new(false));
        let (name, flag) = (fifo.clone(), gone.clone());
        let writer = thread::Builder::new().spawn(move || {
            // open(2): with O_NONBLOCK clear, a write-only open of a FIFO
            // waits until a reader opens it.
            let out = File::options().write(true).open(&name);
            remove(&name);
            if let (Ok(mut out), false) = (out, flag.load(Ordering::Acquire)) {
                // A reader that closes early ends the copy with EPIPE, and
                // dropping `reader` then passes EPIPE to the pipe's writer.
                let _ = io::copy(&mut reader, &mut out);
            }
        });
        if let Err(e) = writer {
            remove(&fifo);
            return Err(e);
        }
        // The next child holds the only write end, so end of file on
        // `watch` means the child has exited or closed it.
        let watched = io::pipe().and_then(|(mut watch, held)| {
            crate::launch::inherit(held.as_raw_fd(), false)?;
            let (name, flag) = (fifo.clone(), gone.clone());
            thread::Builder::new().spawn(move || {
                let _ = io::copy(&mut watch, &mut io::sink());
                release(&flag, &name);
            })?;
            Ok(held)
        });
        match watched {
            Ok(held) => Ok(PipeOperand {
                path: fifo.into_os_string(),
                _held: held.into(),
            }),
            Err(e) => {
                release(&gone, &fifo);
                Err(e)
            }
        }
    }
}
