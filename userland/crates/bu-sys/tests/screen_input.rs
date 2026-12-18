//! Keep this pipe in its own process. A concurrent fork for stty or
//! kill can hold the writer until exec and postpone the EOF notification.
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
use bu_sys::{process, screen::*};
use std::{
    io::{self, Write},
    os::fd::AsFd,
    time::Duration,
};

#[test]
fn input_readiness() -> io::Result<()> {
    let (mut master, slave) = process::terminal_pair()?;
    let fd = slave.as_fd();
    master.write_all(b"line\n")?;
    assert!(poll_input(Some(fd), Duration::from_secs(1))?);
    discard_input(fd)?;
    assert!(!poll_input(Some(fd), Duration::ZERO)?);
    let (r, mut w) = io::pipe()?;
    assert!(!poll_input(Some(r.as_fd()), Duration::ZERO)?);
    w.write_all(b"\xffa")?;
    let mut b = [0];
    for byte in [0xff, b'a'] {
        assert!(poll_input(Some(r.as_fd()), Duration::ZERO)?);
        assert_eq!(read_input(r.as_fd(), &mut b)?, 1);
        assert_eq!(b[0], byte);
    }
    drop(w);
    assert!(poll_input(Some(r.as_fd()), Duration::ZERO)?);
    assert_eq!(read_input(r.as_fd(), &mut b)?, 0);
    assert!(!poll_input(None, Duration::ZERO)?);
    Ok(())
}
