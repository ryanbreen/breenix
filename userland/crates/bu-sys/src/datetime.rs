//! Clock and descriptor operations for date and touch.
#[cfg(target_os = "linux")]
pub use crate::os::posix::datetime::set_fd_times;
use libbreenix::types::{clock, Timespec};
use std::io;

extern "C" {
    fn clock_getres(clock: i32, res: *mut Timespec) -> i32;
    #[cfg(target_os = "breenix")]
    fn futimens(fd: i32, times: *const Timespec) -> i32;
}

pub fn resolution() -> io::Result<crate::Timespec> {
    let mut ts = Timespec::new();
    // SAFETY: ts is a writable C-layout timestamp for the duration of the call.
    if unsafe { clock_getres(clock::REALTIME as i32, &mut ts) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(crate::os::timestamp(ts))
}

#[cfg(target_os = "breenix")]
pub fn set_fd_times(fd: i32, accessed: (i64, i64), modified: (i64, i64)) -> io::Result<()> {
    let times = [accessed, modified].map(|(tv_sec, tv_nsec)| Timespec { tv_sec, tv_nsec });
    // SAFETY: both C-layout timestamps remain live until futimens returns.
    if unsafe { futimens(fd, times.as_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
