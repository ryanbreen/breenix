//! Selected cases for the processes suite. Each runs in a separate child.
use super::{
    become_user, check, fail, fs, io, sc, task, want_eq, want_err, CaseResult, EINVAL, EPERM,
};
use libbreenix::syscall::nr;

// uname(2), Rust libc utsname. The six fields include a terminating NUL.
type Uts = [[u8; 65]; 6];

fn uname() -> Result<Uts, super::CaseError> {
    let mut fields = [[0; 65]; 6];
    want_eq("uname", sc(nr::UNAME, &[fields.as_mut_ptr() as u64]), 0)?;
    Ok(fields)
}

fn set_name(number: u64, value: &[u8]) -> i64 {
    sc(number, &[value.as_ptr() as u64, value.len() as u64])
}

pub fn names() -> CaseResult {
    let before = uname()?;
    for (number, field, path) in [
        (nr::SETHOSTNAME, 1, "/proc/sys/kernel/hostname"),
        (nr::SETDOMAINNAME, 5, "/proc/sys/kernel/domainname"),
    ] {
        let old = &before[field];
        let len = old
            .iter()
            .position(|&c| c == 0)
            .ok_or("unterminated utsname".to_string())?;
        want_err(path, set_name(number, &[b'x'; 65]), EINVAL)?;
        let value = [b'y'; 64];
        want_eq(path, set_name(number, &value), 0)?;
        // Restore the global name even when a read or an assertion fails.
        let observed = uname();
        let proc = std::fs::read(path);
        let written = fs::open(path, fs::O_WRONLY).and_then(|fd| io::write(fd, b"kc-test\n"));
        let after_write = uname();
        let restored = set_name(number, &old[..len]);
        want_eq("restore utsname", restored, 0)?;
        check(
            written? == 8 && &after_write?[field][..8] == b"kc-test\0",
            path,
        )?;
        let observed = observed?;
        check(
            observed[field][..64] == value && observed[field][64] == 0,
            path,
        )?;
        let mut line = value.to_vec();
        line.push(b'\n');
        check(proc.map_err(|e| e.to_string())? == line, path)?;
    }
    task(|| {
        become_user(4812, 4812)?;
        for path in [
            "/proc/sys/kernel/hostname",
            "/proc/sys/kernel/domainname",
            "/proc/sys/kernel/printk",
        ] {
            if fs::open(path, fs::O_WRONLY)
                .and_then(|fd| io::write(fd, b"4\n"))
                .is_ok()
            {
                return Err(format!("unprivileged write to {path}"));
            }
        }
        for number in [nr::SETHOSTNAME, nr::SETDOMAINNAME] {
            if set_name(number, b"denied") != -EPERM {
                return Err("unprivileged name change did not return EPERM".into());
            }
        }
        Ok(())
    })?
    .finish()
}

pub fn sysctl() -> CaseResult {
    let path = "/proc/sys/fs/nr_open";
    check(
        std::fs::read(path).map_err(|e| e.to_string())? == b"4096\n",
        path,
    )?;
    if let Ok(fd) = fs::open(path, fs::O_WRONLY) {
        check(io::write(fd, b"1\n").is_err(), "nr_open accepted a write")?;
    }
    check(
        std::fs::metadata("/proc/sys/kernel/random")
            .map_err(|e| e.to_string())?
            .is_dir(),
        "random is not a directory",
    )
}

pub fn kmsg() -> CaseResult {
    // syslog(2) SIZE_BUFFER. ABI/testing/dev-kmsg requires offset 0.
    check(sc(nr::SYSLOG, &[10]) > 0, "syslog buffer size")?;
    task(|| {
        become_user(4812, 4812)?;
        if fs::open("/dev/kmsg", fs::O_RDONLY).is_ok() || sc(nr::SYSLOG, &[5]) != -EPERM {
            return Err("unprivileged kernel log read or clear".into());
        }
        Ok(())
    })?
    .finish()?;
    let fd = fs::open("/dev/kmsg", fs::O_RDWR | fs::O_NONBLOCK)?;
    for whence in [fs::SEEK_SET, 3 /* Rust libc SEEK_DATA */, fs::SEEK_END] {
        check(fs::lseek(fd, 0, whence)? == 0, "kmsg seek")?;
    }
    let message = b"<11>breenix-kmsg-case\n";
    check(io::write(fd, message)? == message.len(), "short kmsg write")?;
    let mut poll = [io::PollFd::new(fd, io::poll_events::POLLIN)];
    check(
        io::poll(&mut poll, 0)? == 1 && poll[0].revents & io::poll_events::POLLIN != 0,
        "record did not make kmsg readable",
    )?;
    // Other CPUs can log between the seek and our write.
    let mut buf = [0; 8192];
    while super::case_ms_left() > 500 {
        let n = io::read(fd, &mut buf)?;
        let line = std::str::from_utf8(&buf[..n]).map_err(|e| e.to_string())?;
        let (header, body) = line
            .split_once(';')
            .ok_or("missing kmsg separator".to_string())?;
        check(body.lines().count() == 1, "read crossed a record boundary")?;
        if body == "breenix-kmsg-case\n" {
            let mut fields = header.split(',');
            check(
                fields.next() == Some("11")
                    && fields.next().and_then(|s| s.parse::<u64>().ok()).is_some()
                    && fields.next().and_then(|s| s.parse::<u64>().ok()).is_some()
                    && fields.next() == Some("-"),
                header,
            )?;
            return Ok(());
        }
    }
    fail("missing kmsg test record".to_string())
}
