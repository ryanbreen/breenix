//! Guest cases for the users suite. Each runs in a separate child.
use breenix_suite::suite::CaseResult;
use libbreenix::{accounts::PasswordLock, process, pty, raw, syscall::nr, termios};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};

fn scratch() -> File {
    let path = format!("/tmp/proc-devices-{}", std::process::id());
    let f = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    fs::remove_file(path).unwrap();
    f
}

pub(super) fn locks() -> CaseResult {
    let f = scratch();
    let fd = f.as_raw_fd() as u64;
    let ino = f.metadata().unwrap().ino();
    // flock(2) LOCK_EX and POSIX fcntl F_SETLK on an inclusive byte range.
    let record = PasswordLock {
        start: 7,
        len: 3,
        ..PasswordLock::write()
    };
    unsafe {
        assert_eq!(raw::syscall2(nr::FLOCK, fd, 2), 0);
        assert_eq!(
            raw::syscall3(nr::FCNTL, fd, 6, &record as *const _ as u64),
            0
        );
    }
    let text = fs::read_to_string("/proc/locks").unwrap();
    for (class, range) in [("FLOCK", "0 EOF"), ("POSIX", "7 9")] {
        assert!(
            text.lines().any(|line| {
                let fields: Vec<_> = line.split_whitespace().collect();
                fields.len() == 8
                    && fields[1..4] == [class, "ADVISORY", "WRITE"]
                    && fields[4] == std::process::id().to_string()
                    && fields[5].ends_with(&format!(":{ino}"))
                    && fields[6..].join(" ") == range
            }),
            "{text}"
        );
    }
    Ok(())
}

pub(super) fn slabinfo() -> CaseResult {
    let s = fs::read_to_string("/proc/slabinfo").unwrap();
    assert!(s.starts_with("slabinfo - version: 2.1\n# name "));
    let mut names = std::collections::BTreeSet::new();
    for row in s.lines().skip(2) {
        let f: Vec<_> = row.split_whitespace().collect();
        assert_eq!(f.len(), 16);
        assert!(names.insert(f[0]));
        let n = |i: usize| f[i].parse::<usize>().unwrap();
        assert!(n(1) <= n(2) && n(3) > 0 && n(5) > 0);
        assert_eq!(n(2), n(4) * n(14));
        assert_eq!(f[6..13], [":", "tunables", "0", "0", "0", ":", "slabdata"]);
        assert!(n(13) <= n(14));
    }
    for name in [
        "signal_handlers",
        "fd_table",
        "slab_descriptors",
        "magazine-15",
        "kmalloc-4096",
    ] {
        assert!(names.contains(name), "{name}");
    }
    Ok(())
}

pub(super) fn tpgid() -> CaseResult {
    // A command started by a login shell may already lead a process group.
    if let process::ForkResult::Parent(pid) = process::fork().unwrap() {
        let mut status = 0;
        process::waitpid(pid.raw() as i32, &mut status, 0).unwrap();
        assert_eq!(status, 0);
        return Ok(());
    }
    // POSIX setsid and tcgetpgrp. Keep the master open through the stat read.
    let (_master, path) = pty::openpty().unwrap();
    process::setsid().unwrap();
    let slave = libbreenix::fs::open(
        std::str::from_utf8(pty::slave_path_bytes(&path)).unwrap(),
        libbreenix::fs::O_RDWR | pty::O_NOCTTY as u32,
    )
    .unwrap();
    termios::set_controlling_terminal(slave).unwrap();
    let group = termios::tcgetpgrp(slave).unwrap();
    assert!(group > 0);
    let stat = fs::read_to_string("/proc/self/stat").unwrap();
    assert_eq!(
        stat.rsplit_once(')')
            .unwrap()
            .1
            .split_whitespace()
            .nth(5)
            .unwrap(),
        group.to_string()
    );
    process::exit(0)
}

pub(super) fn descriptors() -> CaseResult {
    let mut f = scratch();
    f.write_all(b"input").unwrap();
    libbreenix::io::dup2(
        libbreenix::Fd::from_raw(f.as_raw_fd() as u64),
        libbreenix::Fd::STDIN,
    )
    .unwrap();
    for (name, suffix) in [
        ("fd", ""),
        ("stdin", "/0"),
        ("stdout", "/1"),
        ("stderr", "/2"),
    ] {
        let path = format!("/dev/{name}");
        assert!(fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            fs::read_link(path).unwrap(),
            std::path::PathBuf::from(format!("/proc/self/fd{suffix}"))
        );
    }
    for path in ["/dev/stdin", "/dev/fd/0"] {
        assert_eq!(fs::read(path).unwrap(), b"input");
    }
    Ok(())
}

pub(super) fn random() -> CaseResult {
    for (name, n) in [("random", 512), ("urandom", 513)] {
        let mut f = File::open(format!("/dev/{name}")).unwrap();
        assert!(f.metadata().unwrap().file_type().is_char_device());
        let mut bytes = [0u8; 513];
        assert_eq!(f.read(&mut bytes).unwrap(), n);
        assert!(bytes[..n].iter().any(|&x| x != 0));
    }
    Ok(())
}

pub(super) fn watchdog() -> CaseResult {
    // The watchdog API specifies int pointers for SETTIMEOUT and GETTIMEOUT.
    let open = || OpenOptions::new().write(true).open("/dev/watchdog");
    let mut f = open().unwrap();
    let ioctl = |op, value: &mut i32| unsafe {
        raw::syscall3(nr::IOCTL, f.as_raw_fd() as u64, op, value as *mut _ as u64)
    };
    let busy = open().unwrap_err().raw_os_error();
    let mut seconds = 90;
    let set = ioctl(0xc0045706, &mut seconds);
    let mut readback = 0;
    let get = ioctl(0x80045707, &mut readback);
    let ping = ioctl(0x80045705, &mut readback);
    f.write_all(b"V").unwrap();
    drop(f);
    let mut reopened = open().unwrap();
    reopened.write_all(b"V").unwrap();
    assert_eq!(busy, Some(16)); // POSIX EBUSY
    assert_eq!((set, get, ping, seconds, readback), (0, 0, 0, 90, 90));
    Ok(())
}
