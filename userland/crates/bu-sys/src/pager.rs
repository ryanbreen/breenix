use crate::signal::{SIGINT, SIGQUIT, SIG_IGN};
use std::io;

/// Keep the reader alive until its pager has restored the terminal.
/// Catch before spawn to cover even a pager that runs before spawn returns.
/// POSIX exec resets caught signals and preserves inherited ignores.
pub fn with_pager_signals(run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    extern "C" fn catch(_: i32) {}

    fn protect(sig: i32, run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
        // SAFETY: catch is a static C signal handler and does no work.
        let old = unsafe { super::signal(sig, catch as *const () as usize) };
        if old == super::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
        let restore = || {
            // SAFETY: restore this signal's previous disposition.
            if unsafe { super::signal(sig, old) } == super::SIG_ERR {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        };
        if old == SIG_IGN as usize {
            restore()?;
            return run();
        }
        let result = run();
        restore()?;
        result
    }

    protect(SIGINT, || protect(SIGQUIT, run))
}

pub fn on_exit(cleanup: extern "C" fn()) -> io::Result<()> {
    extern "C" {
        fn atexit(f: extern "C" fn()) -> i32;
    }
    // SAFETY: the callback has the atexit(3) ABI and static lifetime.
    if unsafe { atexit(cleanup) } == 0 {
        Ok(())
    } else {
        Err(io::Error::other("atexit"))
    }
}
