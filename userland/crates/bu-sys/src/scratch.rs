//! Named temporary files for a single-process external sort.
use super::{signal, SIG_DFL, SIG_ERR};
use std::cell::UnsafeCell;
use std::ffi::{c_char, CString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Mutex;

extern "C" {
    fn getpid() -> i32;
    fn unlink(path: *const c_char) -> i32;
    fn raise(sig: i32) -> i32;
}

const IDLE: i32 = 0;
const EDITING: i32 = -1;
// Positive values are pending signals. A handler interrupting create_new
// must wait for the result: the path might belong to someone else.
static STATE: AtomicI32 = AtomicI32::new(IDLE);
static OWNER: AtomicI32 = AtomicI32::new(0);
static INSTALLED: Mutex<bool> = Mutex::new(false);

struct Paths(UnsafeCell<Vec<CString>>);
// SAFETY: writers serialize with INSTALLED and hold EDITING throughout
// mutation. Only the handler that takes IDLE can read the vector.
unsafe impl Sync for Paths {}
static PATHS: Paths = Paths(UnsafeCell::new(Vec::new()));

extern "C" fn terminate(sig: i32) {
    if STATE.swap(sig, Ordering::AcqRel) != IDLE {
        return;
    }
    // SAFETY: the paths stay frozen through termination. Use only
    // async-signal-safe calls and already terminated byte strings.
    unsafe {
        // A compressor between fork and exec inherits the handler, but
        // must never remove its parent's runs.
        if getpid() == OWNER.load(Ordering::Relaxed) {
            for path in &*PATHS.0.get() {
                unlink(path.as_ptr());
            }
        }
        signal(sig, SIG_DFL);
        raise(sig);
    }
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
        OWNER.store(std::process::id() as i32, Ordering::Relaxed);
        use super::signal::{
            SIGALRM, SIGHUP, SIGINT, SIGPIPE, SIGQUIT, SIGTERM, SIGXCPU, SIGXFSZ, SIG_IGN,
        };
        for sig in [
            SIGHUP, SIGINT, SIGTERM, SIGQUIT, SIGALRM, SIGXCPU, SIGXFSZ, SIGPIPE,
        ] {
            // Preserve dispositions inherited from nohup or a background shell.
            #[cfg(target_os = "breenix")]
            {
                use super::signal::{sigaction, Sigaction};
                let mut old = Sigaction::default();
                sigaction(sig, None, Some(&mut old))
                    .map_err(|e| io::Error::other(crate::errno_name(&e)))?;
                if old.handler == SIG_IGN {
                    continue;
                }
            }
            // SAFETY: terminate has the C signal handler ABI and static lifetime.
            let previous = unsafe { signal(sig, terminate as *const () as usize) };
            if previous == SIG_ERR {
                return Err(io::Error::last_os_error());
            }
            // Native tools cannot query dispositions with a Breenix syscall.
            #[cfg(not(target_os = "breenix"))]
            if previous == SIG_IGN as usize {
                // SAFETY: restore the disposition just returned for this signal.
                if unsafe { signal(sig, previous) } == SIG_ERR {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        *installed = true;
    }
    STATE
        .compare_exchange(IDLE, EDITING, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| io::Error::from(io::ErrorKind::Interrupted))?;
    let _edit = Edit;
    // SAFETY: no other writer or handler can access PATHS until Edit drops.
    action(unsafe { &mut *PATHS.0.get() })
}

pub struct ScratchFile(PathBuf);

impl ScratchFile {
    /// Install process-wide termination cleanup on first use. Only the
    /// creating process should own the guard or drop it after a fork.
    pub fn create(path: PathBuf) -> io::Result<(Self, File)> {
        let name = CString::new(path.as_os_str().as_bytes())?;
        edit(|paths| {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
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
