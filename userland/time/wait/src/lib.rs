//! Private wait4(2) adapter for time. Both Breenix ABIs use LP64.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub use bu_sys::process::{reap, Usage};
use std::{
    io,
    os::unix::process::CommandExt,
    process::{Child, Command},
};
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
use std::{os::unix::process::ExitStatusExt, process::ExitStatus};

// getrusage(2), in ABI order. timeval contains seconds and microseconds.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[repr(C)]
#[derive(Default)]
pub struct Usage {
    pub user: [i64; 2],
    pub system: [i64; 2],
    pub maxrss: i64,
    pub ixrss: i64,
    pub idrss: i64,
    pub isrss: i64,
    pub minflt: i64,
    pub majflt: i64,
    pub nswap: i64,
    pub inblock: i64,
    pub oublock: i64,
    pub msgsnd: i64,
    pub msgrcv: i64,
    pub nsignals: i64,
    pub nvcsw: i64,
    pub nivcsw: i64,
}
extern "C" {
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn wait4(pid: i32, status: *mut i32, options: i32, usage: *mut Usage) -> i32;
    fn signal(number: i32, handler: usize) -> usize;
}

pub fn spawn(command: &mut Command) -> io::Result<Child> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use bu_sys::signal::{SIGINT, SIGQUIT, SIG_IGN};
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let (sigint, sigquit, ignore) = (2, 3, 1);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let (sigint, sigquit, ignore) = (SIGINT, SIGQUIT, SIG_IGN as usize);
    // Protect time before the child can run. Only the command gets the
    // original dispositions, including signals ignored by the caller.
    for sig in [sigint, sigquit] {
        // SAFETY: valid Unix dispositions. The child only calls signal(2)
        // and reads errno between fork and exec.
        unsafe {
            let old = signal(sig, ignore);
            if old == usize::MAX {
                return Err(io::Error::last_os_error());
            }
            command.pre_exec(move || {
                if signal(sig, old) == usize::MAX {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    command.spawn()
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn reap(child: Child) -> io::Result<(ExitStatus, Usage)> {
    let mut usage = Usage::default();
    let mut status = 0;
    loop {
        // SAFETY: the two outputs are live, aligned, non-overlapping and writable.
        let result = unsafe { wait4(child.id() as i32, &mut status, 0, &mut usage) };
        if result > 0 {
            return Ok((ExitStatus::from_raw(status), usage));
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}
