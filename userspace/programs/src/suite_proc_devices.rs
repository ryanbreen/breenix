//! Guest cases for the users suite. Each runs in a separate child.
use crate::suite_terminal::on_terminal;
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
    // One that sleeps for the lock is listed behind it, and no longer once it was killed,
    // though the file stays open.
    let asleep = || {
        let text = fs::read_to_string("/proc/locks").unwrap();
        text.lines().filter(|line| line.contains("-> FLOCK") && line.contains(&format!(":{ino} "))).count()
    };
    let process::ForkResult::Parent(pid) = process::fork().unwrap() else {
        let other = File::open(format!("/proc/self/fd/{fd}")).unwrap();
        // SAFETY: flock takes a descriptor and a number.
        unsafe { raw::syscall2(nr::FLOCK, other.as_raw_fd() as u64, 2) };
        process::exit(1)
    };
    let pid = pid.raw() as i32;
    let start = std::time::Instant::now();
    while asleep() == 0 && start.elapsed().as_secs() < 10 {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let listed = asleep();
    libbreenix::signal::kill(pid, libbreenix::signal::SIGKILL).unwrap();
    let mut status = 0;
    process::waitpid(pid, &mut status, 0).unwrap();
    assert_eq!((listed, status, asleep()), (1, libbreenix::signal::SIGKILL, 0));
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

#[cfg(target_arch = "x86_64")]
const VECTORS: (u64, u64) = (295, 296);
#[cfg(target_arch = "aarch64")]
const VECTORS: (u64, u64) = (69, 70);

/// pread(2), pwrite(2), and their vector forms on devices without a position
/// (null(4), full(4), random(4)), and lseek(2)'s ESPIPE on a terminal.
pub(super) fn offsets() -> CaseResult {
    const EBADF: i64 = -9;
    const EINVAL: i64 = -22;
    const ENOSPC: i64 = -28;
    const ESPIPE: i64 = -29;
    let call = |op, fd, at: *mut u8, offset: i64| unsafe {
        raw::syscall4(op, fd, at as u64, 8, offset as u64) as i64
    };
    let vector = |op, fd, at: *mut u8, offset: i64| unsafe {
        // Two struct iovec entries of 3 and 5 bytes (readv(2)).
        let iov = [at as u64, 3, at.add(3) as u64, 5];
        raw::syscall4(op, fd, iov.as_ptr() as u64, 2, offset as u64) as i64
    };
    let open = |name: &str, read, write| {
        OpenOptions::new().read(read).write(write).open(format!("/dev/{name}")).unwrap()
    };
    for (name, reads, writes) in [
        ("null", 0, 8), ("zero", 8, 8), ("full", 8, ENOSPC), ("random", 8, 8), ("urandom", 8, 8),
    ] {
        let f = open(name, true, true);
        let fd = f.as_raw_fd() as u64;
        for offset in [0, 7, i64::MAX - 8] {
            let mut bytes = [0xa5u8; 8];
            let at = bytes.as_mut_ptr();
            assert_eq!(call(nr::PWRITE64, fd, at, offset), writes, "pwrite {name} at {offset}");
            assert_eq!(vector(VECTORS.1, fd, at, offset), writes, "pwritev {name} at {offset}");
            assert_eq!(call(nr::PREAD64, fd, at, offset), reads, "pread {name} at {offset}");
            match name {
                "null" => assert_eq!(bytes, [0xa5; 8], "pread {name}"),
                "zero" | "full" => assert_eq!(bytes, [0; 8], "pread {name}"),
                _ => {}
            }
            let mut bytes = [0xa5u8; 8];
            assert_eq!(vector(VECTORS.0, fd, bytes.as_mut_ptr(), offset), reads, "preadv {name} at {offset}");
            if matches!(name, "zero" | "full") {
                assert_eq!(bytes, [0; 8], "preadv {name}");
            }
            let seek = unsafe { raw::syscall3(nr::LSEEK, fd, offset as u64, 0) } as i64;
            assert_eq!(seek, 0, "lseek {name}");
        }
        let mut bytes = [0u8; 8];
        let at = bytes.as_mut_ptr();
        assert_eq!(call(nr::PREAD64, fd, at, -1), EINVAL, "pread {name} at -1");
        assert_eq!(call(nr::PWRITE64, fd, at, -1), EINVAL, "pwrite {name} at -1");
        let (reader, writer) = (open(name, true, false), open(name, false, true));
        assert_eq!(call(nr::PWRITE64, reader.as_raw_fd() as u64, at, 0), EBADF, "pwrite {name}, read only");
        assert_eq!(call(nr::PREAD64, writer.as_raw_fd() as u64, at, 0), EBADF, "pread {name}, write only");
    }
    // random(4) limits a whole call, however many buffers it fills.
    let (random, mut bytes) = (open("random", true, false), [0u8; 513]);
    let at = bytes.as_mut_ptr() as u64;
    let iov = [at, 512, at + 512, 1];
    let limited = unsafe { raw::syscall4(VECTORS.0, random.as_raw_fd() as u64, iov.as_ptr() as u64, 2, 7) } as i64;
    // A new uinput names no device yet: EAGAIN is its read, not a refused offset.
    let unnamed = call(nr::PREAD64, open("uinput", true, true).as_raw_fd() as u64, bytes.as_mut_ptr(), 7);
    assert_eq!((limited, unnamed), (512, -11), "preadv random, and pread uinput");
    // vcs(4): the screen has a size and offsets, so pread names one cell.
    let mut screen = open("vcsa1", true, false);
    let mut header = [0u8; 2];
    screen.read_exact(&mut header).unwrap();
    let mut columns = 0u8;
    let one = |at: *mut u8, offset: u64| unsafe {
        raw::syscall4(nr::PREAD64, screen.as_raw_fd() as u64, at as u64, 1, offset) as i64
    };
    assert_eq!((one(&mut columns, 1), columns), (1, header[1]), "pread vcsa1");
    let end = 4 + 2 * u64::from(header[0]) * u64::from(header[1]);
    assert_eq!(one(&mut columns, end), 0, "pread vcsa1 at its end");

    let (terminal, mut bytes) = (open("tty8", true, true), [0u8; 8]);
    let fd = terminal.as_raw_fd() as u64;
    for op in [nr::PREAD64, nr::PWRITE64] {
        assert_eq!(call(op, fd, bytes.as_mut_ptr(), 0), ESPIPE, "a terminal");
    }
    for op in [VECTORS.0, VECTORS.1] {
        assert_eq!(vector(op, fd, bytes.as_mut_ptr(), 0), ESPIPE, "a terminal");
    }
    // The terminal's screen stays allocated until it is given back (ioctl_vt(2), VT_DISALLOCATE).
    drop(terminal);
    let console = open("tty0", true, true);
    let given_back = unsafe { raw::syscall3(nr::IOCTL, console.as_raw_fd() as u64, 0x5608, 8) } as i64;
    assert_eq!(given_back, 0, "the terminal's screen is given back");
    Ok(())
}

/// termios(3) ISIG and ECHO: the terminal echoes ^C and no newline. This is
/// the `terminal` case of userland/psh/suite up to its ^C (#4148).
pub(super) fn interrupt_echo() -> CaseResult {
    let shown = on_terminal(
        &["/usr/bin/psh", "-i"],
        &[("TERM", "xterm"), ("PS1", "$(echo ready >>/dev/tty)\n")],
        &[
            (b"ready\r\n", b"cat && echo no\r"),
            (b"echo no\r\n", b"line\r"),
            (b"line\r\nline\r\n", b"\x03"),
            (b"^Cready\r\n", b"exit\r"),
        ],
    );
    assert!(!shown.windows(4).any(|window| window == b"^C\r\n"), "{:?}", String::from_utf8_lossy(&shown));
    Ok(())
}

/// One preadv(2) of /dev/ufs takes one request and fills the buffers in order
/// (docs/fs/ufs.md). A Getattr is only a header, and a Lookup goes past it.
pub(super) fn record_vectors() -> CaseResult {
    use ufs_abi::{payload::{Attr, ROOT, S_IFDIR}, Op, Reply, Request, MAX_DATA, REQUEST_HEADER};
    let directory = format!("/tmp/record-vectors-{}", std::process::id());
    fs::create_dir(&directory).unwrap();
    let mut device = OpenOptions::new().read(true).write(true).open("/dev/ufs").unwrap();
    let fd = device.as_raw_fd() as u32;
    // SAFETY: the mount data is a live u32 descriptor, copied during mount.
    unsafe { libbreenix::fs::mount("vectors", &directory, "ufs", 0, (&fd as *const u32).cast()) }.unwrap();
    let root = directory.clone();
    let client = std::thread::spawn(move || {
        let found = fs::metadata(&root).map(|attrs| attrs.is_dir());
        (found.ok(), fs::metadata(format!("{root}/absent")).unwrap_err().raw_os_error())
    });
    let mut operations = Vec::new();
    while operations.last() != Some(&Op::Lookup) {
        let (mut header, mut payload) = ([0u8; REQUEST_HEADER], vec![0u8; MAX_DATA]);
        let iov = [header.as_mut_ptr() as u64, header.len() as u64, payload.as_mut_ptr() as u64, payload.len() as u64];
        let n = unsafe { raw::syscall4(VECTORS.0, fd as u64, iov.as_ptr() as u64, 2, 0) } as i64;
        assert!(n >= REQUEST_HEADER as i64, "preadv gave {n} after {operations:?}");
        let mut message = header.to_vec();
        message.extend_from_slice(&payload[..n as usize - REQUEST_HEADER]);
        let request = Request::decode(&message).unwrap();
        let mut attrs = [0u8; Attr::SIZE];
        let (errno, answer) = if request.op == Op::Getattr {
            Attr { node: ROOT, size: 0, mode: S_IFDIR | 0o755, nlink: 2, uid: 0, gid: 0, atime_ns: 0, mtime_ns: 0 }
                .encode(&mut attrs).unwrap();
            (0, &attrs[..])
        } else {
            assert_eq!((request.op, request.payload), (Op::Lookup, &b"\x06\0absent"[..]));
            (-2, &[][..])
        };
        let mut reply = [0u8; 128];
        let n = Reply { id: request.id, errno, payload: answer }.encode(&mut reply).unwrap();
        assert_eq!(device.write(&reply[..n]).unwrap(), n);
        operations.push(request.op);
    }
    assert!(operations.contains(&Op::Getattr), "{operations:?}");
    assert_eq!(client.join().unwrap(), (Some(true), Some(2)));
    libbreenix::fs::umount2(&directory, 0).unwrap();
    fs::remove_dir(&directory).unwrap();
    Ok(())
}

/// A shell whose foreground job ends or stops by a terminal signal starts its
/// prompt on a new line of the terminal, wherever standard error goes.
pub(super) fn prompt_line() -> CaseResult {
    // The job says when it runs: until then bsh may still hold the terminal raw. init_shell says it
    // itself, and that line would part the echo of a word typed earlier from cat's copy of it.
    let job: &[u8] = b"/usr/bin/psh -c \"echo ready; exec cat\"\r";
    // bsh writes its prompt to standard error, and is no session without a terminal there. TERM
    // keeps the marks of its editor away from the prompt.
    on_terminal(&["/usr/bin/psh", "-c", "exec /bin/bsh 2>&1"], &[("TERM", "dumb")], &[
        (b"> ", job),
        (b"ready\r\n", b"line\r"),
        (b"line\r\nline\r\n", b"\x03"),
        (b"^C\r\nbsh ", job),
        (b"ready\r\n", b"more\r"),
        (b"more\r\nmore\r\n", b"\x1a"),
        (b"^Z\r\n[1] + Stopped ", b"exit\r"),
        (b"there are stopped jobs\r\nbsh ", b"exit\r"),
    ]);
    on_terminal(&["/usr/libexec/breenix/init_shell"], &[("TERM", "xterm")], &[
        (b"breenix> ", b"cat | cat\r"),
        (b"cat | cat\r\n\r\n", b"line\r"),
        (b"line\r\nline\r\n", b"\x03"),
        (b"^C\r\nbreenix> ", b"cat\r"),
        (b"cat\r\n\r\nRunning: cat\r\n", b"more\r"),
        (b"more\r\nmore\r\n", b"\x1a"),
        (b"^Z\r\n", b"fg\r"),
        (b"] cat\r\n", b"last\r"),
        (b"last\r\nlast\r\n", b"\x03"),
        (b"^C\r\nbreenix> ", b"\x04"),
    ]);
    Ok(())
}
