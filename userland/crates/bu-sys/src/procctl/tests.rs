use super::*;
use std::process::{Command, Stdio};

fn sleeper(seconds: &str) -> std::process::Child {
    Command::new("sleep")
        .arg(seconds)
        .stdin(Stdio::null())
        .spawn()
        .unwrap()
}

#[test]
fn a_watch_sees_the_exit_and_a_timeout_does_not() {
    let short = sleeper("0.2");
    let long = sleeper("30");
    let short_watch = Watch::open(short.id() as i32).unwrap();
    let long_watch = Watch::open(long.id() as i32).unwrap();
    // kill(2) still finds a zombie, so reap the child as a parent would.
    let reaper = std::thread::spawn(move || {
        let mut short = short;
        short.wait().unwrap()
    });
    let none = wait_exits(&[&long_watch], Some(Duration::from_millis(100))).unwrap();
    assert!(none.is_empty());
    let done = wait_exits(&[&long_watch, &short_watch], Some(Duration::from_secs(20))).unwrap();
    assert_eq!(done, [1]);
    reaper.join().unwrap();
    let mut long = long;
    long.kill().unwrap();
    long.wait().unwrap();
}

#[test]
fn an_absent_process_cannot_be_watched() {
    // PIDs never exceed 2^22 on Linux (proc(5) pid_max) or 99999 on macOS
    // and FreeBSD.
    let error = Watch::open(i32::MAX).err().unwrap();
    assert_eq!(error.raw_os_error(), Some(crate::errno::ESRCH));
}

#[cfg(target_os = "linux")]
#[test]
fn pipe_sizes_round_trip_and_count_unread_bytes() {
    use std::io::Write;
    use std::os::fd::AsRawFd;
    let (reader, mut writer) = std::io::pipe().unwrap();
    assert_eq!(set_pipe_size(writer.as_raw_fd(), 4096).unwrap(), 4096);
    assert_eq!(pipe_size(reader.as_raw_fd()).unwrap(), 4096);
    // pipe(7): the kernel rounds a request up to whole pages.
    assert_eq!(set_pipe_size(writer.as_raw_fd(), 5000).unwrap(), 8192);
    writer.write_all(b"0123456789").unwrap();
    assert_eq!(unread_bytes(reader.as_raw_fd()).unwrap(), 10);
    let file = std::fs::File::open("/").unwrap();
    assert_eq!(
        pipe_size(file.as_raw_fd()).err().unwrap().raw_os_error(),
        Some(crate::errno::EBADF)
    );
}

#[cfg(not(target_os = "linux"))]
#[test]
fn hosts_without_pipe_sizes_say_so() {
    use std::os::fd::AsRawFd;
    let (reader, _writer) = std::io::pipe().unwrap();
    assert_eq!(pipe_size(reader.as_raw_fd()).err().unwrap().raw_os_error(), Some(78));
    assert_eq!(set_ctrl_alt_del(true).err().unwrap().raw_os_error(), Some(78));
}
