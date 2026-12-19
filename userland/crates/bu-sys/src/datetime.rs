//! Clock and descriptor operations for date and touch.
use libbreenix::types::{clock, Timespec};
use std::io;

extern "C" {
    fn clock_getres(clock: i32, res: *mut Timespec) -> i32;
    #[cfg(target_os = "breenix")]
    fn futimens(fd: i32, times: *const Timespec) -> i32;
}

pub fn resolution() -> io::Result<crate::Timespec> {
    let mut ts = Timespec::new();
    // SAFETY: clock_getres(2) writes one C-layout timestamp to the exclusive
    // record. Std does not report a clock's resolution.
    if unsafe { clock_getres(clock::REALTIME as i32, &mut ts) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(crate::os::timestamp(ts))
}

#[cfg(target_os = "breenix")]
pub fn set_fd_times(fd: i32, accessed: (i64, i64), modified: (i64, i64)) -> io::Result<()> {
    let times = [accessed, modified].map(|(tv_sec, tv_nsec)| Timespec { tv_sec, tv_nsec });
    // SAFETY: futimens(2) checks the number and only reads two live C-layout
    // timestamps. Std's set_times lacks the NOW and OMIT markers.
    if unsafe { futimens(fd, times.as_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
