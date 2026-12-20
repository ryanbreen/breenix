//! Named temporary files for a single-process external sort.
use super::{
    set_disposition,
    signal::{sigaction, Sigaction, SIG_DFL, SIG_IGN},
    Handler,
};
use std::cell::UnsafeCell;
use std::ffi::{c_char, CString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::sync::Mutex;

extern "C" {
    fn unlink(path: *const c_char) -> i32;
    fn raise(sig: i32) -> i32;
}

const IDLE: i32 = 0;
const EDITING: i32 = -1;
// Positive values are pending signals. A handler interrupting create_new
// must wait for the result: the path might belong to someone else.
static STATE: AtomicI32 = AtomicI32::new(IDLE);
static OWNER: AtomicU32 = AtomicU32::new(0);
static INSTALLED: Mutex<bool> = Mutex::new(false);

struct Paths(UnsafeCell<Vec<CString>>);
// SAFETY: writers serialize with INSTALLED and hold EDITING throughout
// mutation. Only the handler that takes IDLE can read the vector, so no
// access overlaps a write. Std's locks are not documented as
// async-signal-safe, so a Mutex cannot serve the handler.
unsafe impl Sync for Paths {}
static PATHS: Paths = Paths(UnsafeCell::new(Vec::new()));

extern "C" fn terminate(sig: i32) {
    if STATE.swap(sig, Ordering::AcqRel) != IDLE {
        return;
    }
    // A compressor between fork and exec inherits the handler, but must not
    // remove its parent's runs.
    if std::process::id() == OWNER.load(Ordering::Relaxed) {
        // SAFETY: taking IDLE excludes an active editor. While STATE is
        // positive, edit returns Interrupted before touching PATHS.
        // A std lock is not documented as async-signal-safe.
        for path in unsafe { &*PATHS.0.get() } {
            // SAFETY: unlink(2) only reads the terminated string, which the
            // frozen vector keeps alive. Std's remove_file can allocate,
            // which a signal handler must not do.
            unsafe { unlink(path.as_ptr()) };
        }
    }
    let _ = set_disposition(sig, SIG_DFL);
    // SAFETY: raise(3) takes one integer and is async-signal-safe. Std
    // cannot send a signal.
    unsafe { raise(sig) };
    // The signal is normally masked until this handler returns.
}

struct Edit;
impl Drop for Edit {
    fn drop(&mut self) {
        let pending = STATE.swap(IDLE, Ordering::AcqRel);
        if pending > 0 {
            terminate(pending);
        }
    }
}

fn edit<T>(action: impl FnOnce(&mut Vec<CString>) -> io::Result<T>) -> io::Result<T> {
    let mut installed = INSTALLED.lock().unwrap();
    if !*installed {
        OWNER.store(std::process::id(), Ordering::Relaxed);
        use super::signal::{SIGALRM, SIGHUP, SIGINT, SIGPIPE, SIGQUIT, SIGTERM, SIGXCPU, SIGXFSZ};
        for sig in [
            SIGHUP, SIGINT, SIGTERM, SIGQUIT, SIGALRM, SIGXCPU, SIGXFSZ, SIGPIPE,
        ] {
            // Preserve dispositions inherited from nohup or a background shell.
            let mut old = Sigaction::default();
            sigaction(sig, None, Some(&mut old))
                .map_err(|e| io::Error::other(crate::errno_name(&e)))?;
            if old.handler != SIG_IGN {
                set_disposition(sig, Handler::call(terminate))?;
            }
        }
        *installed = true;
    }
    STATE
        .compare_exchange(IDLE, EDITING, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| io::Error::from(io::ErrorKind::Interrupted))?;
    let _edit = Edit;
    // SAFETY: the INSTALLED guard excludes other writers, and EDITING keeps
    // a handler from reading PATHS until Edit drops. A std lock is not
    // documented as async-signal-safe.
    action(unsafe { &mut *PATHS.0.get() })
}

pub struct ScratchFile(PathBuf);

impl ScratchFile {
    /// Install process-wide termination cleanup on first use. Only the
    /// creating process should own the guard or drop it after a fork.
    pub fn create(path: PathBuf) -> io::Result<(Self, File)> {
        Self::create_with_mode(path, 0o600)
    }

    /// Request creation permissions subject to the process umask.
    pub fn create_with_mode(path: PathBuf, mode: u32) -> io::Result<(Self, File)> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(mode);
        Self::register(path, |path| options.open(path))
    }

    /// Create the file as `entry`, so that a change of a directory in its
    /// path cannot redirect it. Cleanup removes it by `path`.
    pub fn create_at(entry: &crate::Entry, path: PathBuf) -> io::Result<(Self, File)> {
        Self::register(path, |_| entry.create_new(0o600))
    }

    fn register(
        path: PathBuf,
        open: impl FnOnce(&Path) -> io::Result<File>,
    ) -> io::Result<(Self, File)> {
        let name = CString::new(path.as_os_str().as_bytes())?;
        edit(|paths| {
            let file = open(&path)?;
            paths.push(name);
            Ok((Self(path), file))
        })
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchFile {
    fn drop(&mut self) {
        let _ = edit(|paths| {
            let result = std::fs::remove_file(&self.0);
            if let Some(i) = paths
                .iter()
                .position(|p| p.as_bytes() == self.0.as_os_str().as_bytes())
            {
                paths.swap_remove(i);
            }
            result
        });
    }
}
