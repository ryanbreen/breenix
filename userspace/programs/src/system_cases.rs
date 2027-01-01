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
    for action in 2..=4 {
        want_err("syslog NULL", sc(nr::SYSLOG, &[action, 0, 16]), EINVAL)?;
    }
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

pub fn ioprio() -> CaseResult {
    // tools/bcapture/ioprio.txt (-p, -P, -u and -c 2 -n 1).
    const PROCESS: u64 = 1;
    const GROUP: u64 = 2;
    const USER: u64 = 3;
    const SHIFT: u32 = 13;
    // ioprio_set(2), NOTES.
    const RT: u64 = 1 << SHIFT;
    const BE: u64 = 2 << SHIFT;
    const IDLE: u64 = 3 << SHIFT;
    let get = |which, who| sc(nr::IOPRIO_GET, &[which, who]);
    let set = |which, who, value| sc(nr::IOPRIO_SET, &[which, who, value]);
    let parent = super::pid() as u64;
    want_err("unknown selector", get(0, 0), EINVAL)?;
    // tools/bcapture/ioprio.txt: class data above the scheduling level.
    let tid = libbreenix::process::gettid()?.raw();
    for raw in [BE + 8, BE + 16] {
        want_eq("set by TID", set(PROCESS, tid, raw), 0)?;
        want_eq("raw readback", get(PROCESS, 0), raw as i64)?;
    }
    // Linux 6.12: no class has no level, and bits above the sixteenth say nothing.
    for (raw, kept) in [(8, 8), (1 << 16, 0)] {
        want_eq("set of other bits", set(PROCESS, 0, raw), 0)?;
        want_eq("other bits read back", get(PROCESS, 0), kept as i64)?;
    }
    want_err("a level of no class", set(PROCESS, 0, 1), EINVAL)?;
    want_eq("set for the child", set(PROCESS, 0, BE + 16), 0)?;
    let args = super::cargs(&super::strings(&["processes-exec", "ioprio"]));
    let path = super::cpath(super::HELPER);
    let spawned = libbreenix::process::spawnv(path.as_bytes_with_nul(), args.ptrs.as_ptr())?;
    let mut child = super::Child {
        pid: spawned.raw() as i32,
        live: true,
    };
    super::waitid_within(child.pid, super::WNOWAIT)?;
    let zombie = child.pid as u64;
    want_eq("zombie get", get(PROCESS, zombie), 0)?;
    want_eq("zombie set", set(PROCESS, zombie, BE + 6), 0)?;
    want_eq("zombie readback", get(PROCESS, zombie), 0)?;
    child.expect_exit(0, "spawn inherited raw priority")?;
    want_err("unknown class", set(PROCESS, 0, 4 << SHIFT), EINVAL)?;
    want_err("missing task", get(PROCESS, i32::MAX as u64), super::ESRCH)?;
    want_eq("root real-time", set(PROCESS, 0, RT + 2), 0)?;
    want_eq("read by PID", get(PROCESS, parent), (RT + 2) as i64)?;
    task(|| {
        if get(PROCESS, 0) != (RT + 2) as i64 {
            return Err("fork did not inherit I/O priority".into());
        }
        become_user(4812, 4812)?;
        if set(PROCESS, 0, RT) != -EPERM
            || set(PROCESS, i32::MAX as u64, RT) != -EPERM
            || set(PROCESS, parent, IDLE) != -EPERM
            || set(GROUP, 0, IDLE) != -EPERM
        {
            return Err("unprivileged RT or cross-owner change did not fail with EPERM".into());
        }
        if set(PROCESS, 0, IDLE) != 0
            || get(PROCESS, 0) != IDLE as i64
            || get(PROCESS, parent) != (RT + 2) as i64
            || get(GROUP, 0) != (RT + 2) as i64
        {
            return Err("private thread priority or highest group priority".into());
        }
        if set(USER, 4812, BE + 1) != 0
            || get(USER, 4812) != (BE + 1) as i64
            || get(PROCESS, 0) != (BE + 1) as i64
        {
            return Err("user I/O priority update".into());
        }
        Ok(())
    })?
    .finish()?;
    want_eq("parent unchanged", get(PROCESS, 0), (RT + 2) as i64)?;
    want_eq("reset", set(PROCESS, 0, 0), 0)?;
    want_eq("follow nice", get(PROCESS, 0), 0)
}
