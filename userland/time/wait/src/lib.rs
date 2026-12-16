//! Private wait4(2) adapter for time. Both Breenix ABIs use LP64.
use std::{
    io,
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Child, Command, ExitStatus},
};

// getrusage(2), in ABI order. timeval contains seconds and microseconds.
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
    fn wait4(pid: i32, status: *mut i32, options: i32, usage: *mut Usage) -> i32;
    fn signal(number: i32, handler: usize) -> usize;
}

pub fn spawn(command: &mut Command) -> io::Result<Child> {
    const SIG_IGN: usize = 1;
    const SIGINT: i32 = 2;
    const SIGQUIT: i32 = 3;
    // Protect time before the child can run. Only the command gets the
    // original dispositions, including signals ignored by the caller.
    for sig in [SIGINT, SIGQUIT] {
        // SAFETY: valid Unix dispositions. The child only calls signal(2)
        // and reads errno between fork and exec.
        unsafe {
            let old = signal(sig, SIG_IGN);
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
pub fn reap(child: Child) -> io::Result<(ExitStatus, Usage)> {
    let mut usage = Usage::default();
    let mut status = 0;
    loop {
        // SAFETY: the two outputs are live, aligned, non-overlapping and writable.
        let result = unsafe { wait4(child.id() as i32, &mut status, 0, &mut usage) };
        if result > 0 {
            #[cfg(target_os = "macos")]
            {
                // Darwin getrusage(2) reports bytes and its timeval has 32-bit usec.
                usage.maxrss /= 1024;
                for field in [&mut usage.user, &mut usage.system] {
                    field[1] = i64::from(field[1] as i32)
                }
            }
            return Ok((ExitStatus::from_raw(status), usage));
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}
