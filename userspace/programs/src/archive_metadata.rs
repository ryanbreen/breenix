//! Exercise archive metadata through the installed syscall ABI on the test root.
use super::{check, io, CacheFile, CaseResult};
use libbreenix::{
    error::Error,
    fs::*,
    process,
    syscall::{nr, raw},
    Errno, Fd, OwnedFd, Timespec,
};
use std::os::unix::ffi::OsStrExt;

fn refused<T>(result: Result<T, Error>, expected: Errno, what: &str) -> CaseResult {
    let actual = result.err();
    check(
        matches!(actual, Some(Error::Os(e)) if e == expected),
        &format!("{what} expected {expected:?}, got {actual:?}"),
    )
}

fn fixture(tag: &str, test: impl FnOnce(&str, Fd) -> CaseResult) -> CaseResult {
    let file = CacheFile::new(tag);
    let path = file.0.to_str().ok_or("bad fixture path")?;
    let fd = OwnedFd::new(open_with_mode(path, O_CREAT | O_EXCL | O_RDWR, 0o600)?);
    test(path, fd.fd())
}

pub(super) fn keep_size() -> CaseResult {
    fixture("keep", |_, fd| {
        check(write(fd, b"abc")? == 3, "seed")?;
        fallocate(fd, FALLOC_FL_KEEP_SIZE, 1, 8191)?;
        let stat = fstat(fd)?;
        check(stat.st_size == 3 && stat.st_blocks == 16, "reserved sectors beyond EOF")?;
        check(lseek(fd, 0, SEEK_CUR)? == 3, "offset changed")?;
        lseek(fd, 0, SEEK_SET)?;
        let mut buf = [0; 4];
        check(read(fd, &mut buf)? == 3 && &buf[..3] == b"abc", "contents or EOF")?;
        for flag in [FALLOC_FL_COLLAPSE_RANGE, FALLOC_FL_INSERT_RANGE] {
            refused(fallocate(fd, flag, 0, 4096), Errno::EOPNOTSUPP, "unsupported mode")?;
        }
        Ok(())
    })
}

pub(super) fn punch_hole() -> CaseResult {
    fixture("punch", |_, fd| {
        check(write(fd, &[9; 12288])? == 12288, "seed")?;
        refused(fallocate(fd, FALLOC_FL_PUNCH_HOLE, 0, 4096), Errno::EINVAL, "missing KEEP_SIZE")?;
        fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 4095, 4098)?;
        let stat = fstat(fd)?;
        check(stat.st_size == 12288 && stat.st_blocks == 16, "punch accounting")?;
        check(lseek(fd, 0, SEEK_HOLE)? == 4096, "missing hole")?;
        lseek(fd, 4094, SEEK_SET)?;
        let mut buf = [1; 4100];
        check(read(fd, &mut buf)? == 4100 && buf[0] == 9 && buf[1..4099] == [0; 4098]
            && buf[4099] == 9, "punch edges")
    })
}

pub(super) fn zero_range() -> CaseResult {
    fixture("zero", |_, fd| {
        check(write(fd, b"abcd")? == 4, "seed")?;
        fallocate(fd, FALLOC_FL_ZERO_RANGE | FALLOC_FL_KEEP_SIZE, 1, 2)?;
        check(fstat(fd)?.st_size == 4, "KEEP_SIZE")?;
        fallocate(fd, FALLOC_FL_ZERO_RANGE, 4096, 4096)?;
        let stat = fstat(fd)?;
        check(stat.st_size == 8192 && stat.st_blocks == 16, "zero accounting")?;
        lseek(fd, 0, SEEK_SET)?;
        let mut buf = [1; 8192];
        check(read(fd, &mut buf)? == 8192 && &buf[..4] == b"a\0\0d" && buf[4..] == [0; 8188], "zero contents")
    })
}

pub(super) fn rmdir_loop() -> CaseResult {
    let root = format!("/tmp/rmdir-{}", std::process::id());
    mkdir(&root, 0o700)?;
    let dir = format!("{root}/dir");
    let sub = format!("{dir}/sub");
    let empty = format!("{root}/empty");
    for _ in 0..32 {
        mkdir(&dir, 0o700)?;
        mkdir(&sub, 0o700)?;
        rmdir(&sub)?;
        rmdir(&dir)?;
        mkdir(&empty, 0o700)?;
        rmdir(&empty)?;
    }
    rmdir(&root)?;
    Ok(())
}

pub(super) fn vt_lock() -> CaseResult {
    // docs/console/contract.md 4.1 and POSIX O_NOCTTY.
    const LOCK: u64 = 0x560b;
    const UNLOCK: u64 = 0x560c;
    const ACTIVATE: u64 = 0x5606;
    const GETSTATE: u64 = 0x5603;
    let tty = OwnedFd::new(open("/dev/tty0", O_RDWR | 0o400)?);
    let ioctl = |op, arg| Error::from_syscall(unsafe { raw::syscall3(nr::IOCTL, tty.fd().raw(), op, arg) } as i64);
    let mut state = [0u16; 3];
    ioctl(GETSTATE, state.as_mut_ptr() as u64)?;
    let active = u64::from(state[0]);
    as_user(|| {
        refused(ioctl(LOCK, 0), Errno::EPERM, "non-root lock")?;
        refused(ioctl(UNLOCK, 0), Errno::EPERM, "non-root unlock")
    })?;
    ioctl(LOCK, 0)?;
    let other = if active == 1 { 2 } else { 1 };
    let blocked = ioctl(ACTIVATE, other);
    ioctl(UNLOCK, 0)?;
    refused(blocked, Errno::EBUSY, "switch while locked")?;
    ioctl(ACTIVATE, other)?;
    ioctl(ACTIVATE, active)?;
    Ok(())
}

pub(super) fn seek() -> CaseResult {
    fixture("seek", |_, fd| sparse(fd))
}

fn sparse(fd: Fd) -> CaseResult {
    use libbreenix::memory::{mmap, munmap, MAP_SHARED, PROT_READ, PROT_WRITE};
    // BreenFS format::BLOCK_SIZE.
    const BS: i64 = 4096;
    refused(lseek(fd, 0, SEEK_DATA), Errno::ENXIO, "empty file")?;
    check(write(fd, b"a")? == 1, "head write")?;
    lseek(fd, BS * 3, SEEK_SET)?;
    check(write(fd, b"b")? == 1, "tail write")?;
    let end = BS * 3 + 1;
    check(lseek(fd, 1, SEEK_HOLE)? == BS as u64, "first hole")?;
    check(
        lseek(fd, BS + 9, SEEK_DATA)? == (3 * BS) as u64,
        "next extent",
    )?;
    check(
        lseek(fd, BS * 3, SEEK_HOLE)? == end as u64,
        "implicit EOF hole",
    )?;
    refused(lseek(fd, end, SEEK_HOLE), Errno::ENXIO, "EOF")?;
    refused(lseek(fd, end + 1, SEEK_DATA), Errno::ENXIO, "past EOF")?;
    check(
        lseek(fd, 0, SEEK_CUR)? == end as u64,
        "failed seek moved offset",
    )?;

    // Fill the last hole page through a shared mapping. It joins the tail
    // extent before any explicit sync or unmap.
    let page = mmap(
        core::ptr::null_mut(),
        BS as usize,
        PROT_READ | PROT_WRITE,
        MAP_SHARED,
        fd.raw() as i32,
        2 * BS,
    )?;
    // SAFETY: the first byte is inside the writable mapping and below EOF.
    unsafe { page.write_volatile(b'x') };
    let data = lseek(fd, BS, SEEK_DATA);
    let hole = lseek(fd, 2 * BS, SEEK_HOLE);
    munmap(page, BS as usize)?;
    check(
        data? == (2 * BS) as u64 && hole? == end as u64,
        "shared store did not join the tail extent",
    )
}

pub(super) fn root() -> CaseResult {
    fixture("root", root_attributes)
}

fn root_attributes(path: &str, fd: Fd) -> CaseResult {
    let link = CacheFile::new("attribute-link");
    let link = link.0.as_os_str().as_bytes();
    io(std::os::unix::fs::symlink(
        path,
        std::ffi::OsStr::from_bytes(link),
    ))?;
    let key = b"user.\xff";
    let value = b"\0\xff";
    setxattr(link, key, value, XATTR_CREATE)?;
    refused(
        fsetxattr(fd, key, b"", XATTR_CREATE),
        Errno::EEXIST,
        "duplicate",
    )?;
    refused(
        setxattr(path, key, b"", XATTR_CREATE | XATTR_REPLACE),
        Errno::EINVAL,
        "flags",
    )?;
    refused(getxattr(path, key, &mut [0]), Errno::ERANGE, "short get")?;
    check(getxattr(path, key, &mut [])? == value.len(), "get size")?;
    let mut buf = [0; 32];
    check(
        fgetxattr(fd, key, &mut buf)? == value.len() && &buf[..2] == value,
        "binary get",
    )?;
    check(listxattr(path, &mut [])? == key.len() + 1, "list size")?;
    refused(flistxattr(fd, &mut [0]), Errno::ERANGE, "short list")?;
    check(
        flistxattr(fd, &mut buf)? == key.len() + 1 && &buf[..7] == b"user.\xff\0",
        "list bytes",
    )?;
    refused(
        lsetxattr(link, key, value, 0),
        Errno::EPERM,
        "symlink user attribute",
    )?;
    lsetxattr(link, b"security.link", b"L", 0)?;
    check(
        lgetxattr(link, b"security.link", &mut buf)? == 1 && buf[0] == b'L',
        "link get",
    )?;
    check(
        llistxattr(link, &mut buf)? == 14 && &buf[..14] == b"security.link\0",
        "link list",
    )?;
    lremovexattr(link, b"security.link")?;
    let large = vec![0x5a; 65536]; // xattr(7) limit
    fsetxattr(fd, key, &large, XATTR_REPLACE)?;
    let mut out = vec![0; large.len()];
    check(
        getxattr(path, key, &mut out)? == large.len() && out == large,
        "64 KiB round trip",
    )?;
    refused(
        setxattr(path, key, &vec![0; 65537], 0),
        Errno::E2BIG,
        "large value",
    )?;
    fremovexattr(fd, key)?;
    refused(removexattr(path, key), Errno::ENODATA, "missing remove")?;
    refused(
        fsetxattr(fd, key, value, XATTR_REPLACE),
        Errno::ENODATA,
        "missing replace",
    )?;
    refused(
        setxattr(path, b"system.acl", value, 0),
        Errno::EOPNOTSUPP,
        "system namespace",
    )?;
    setxattr(path, b"trusted.private", b"t", 0)?;
    fsetxattr(fd, b"security.label", b"s", 0)?;
    check(
        fgetxattr(fd, b"trusted.private", &mut buf)? == 1 && buf[0] == b't',
        "root trusted get",
    )
}

fn check_atime(path: &str, fd: Fd) -> CaseResult {
    // Rust libc Linux SYS_utimensat. A null path applies the times to fd.
    #[cfg(target_arch = "x86_64")]
    const UTIMENSAT: u64 = 280;
    #[cfg(target_arch = "aarch64")]
    const UTIMENSAT: u64 = 88;
    let times = [Timespec {
        tv_sec: 1,
        tv_nsec: 7,
    }; 2];
    Error::from_syscall(
        unsafe { raw::syscall4(UTIMENSAT, fd.raw(), 0, times.as_ptr() as u64, 0) } as i64,
    )?;
    let quiet = OwnedFd::new(open(path, O_RDONLY | O_NOATIME)?);
    check(read(quiet.fd(), &mut [0])? == 1, "noatime read")?;
    let st = fstat(fd)?;
    check(
        (st.st_atime, st.st_atime_nsec) == (1, 7),
        "noatime changed access time",
    )?;
    let normal = OwnedFd::new(open(path, O_RDONLY)?);
    check(
        read(normal.fd(), &mut [0])? == 1 && fstat(fd)?.st_atime > 1,
        "ordinary read skipped atime",
    )
}

fn unprivileged(path: &str, fd: Fd, private: Fd) -> CaseResult {
    refused(
        fgetxattr(private, b"user.x", &mut []),
        Errno::EACCES,
        "inherited fd read",
    )?;
    refused(
        fremovexattr(private, b"user.x"),
        Errno::EACCES,
        "inherited fd remove",
    )?;
    refused(
        fgetxattr(fd, b"trusted.private", &mut []),
        Errno::ENODATA,
        "trusted get",
    )?;
    let mut names = [0; 64];
    let n = flistxattr(fd, &mut names)?;
    check(
        &names[..n] == b"security.label\0" && listxattr(path, &mut [])? == n,
        "trusted name visible",
    )?;
    check(
        getxattr(path, b"security.label", &mut [])? == 1,
        "security read",
    )?;
    for key in [b"trusted.private".as_slice(), b"security.label"] {
        refused(
            setxattr(path, key, b"bad", 0),
            Errno::EPERM,
            "privileged set",
        )?;
        refused(fremovexattr(fd, key), Errno::EPERM, "privileged remove")?;
    }
    setxattr(path, b"user.owner", b"", 0)?;
    check(
        fgetxattr(fd, b"user.owner", &mut [])? == 0,
        "empty user value",
    )?;
    removexattr(path, b"user.owner")?;
    refused(
        getxattr(path, b"user.owner", &mut []),
        Errno::ENODATA,
        "removed user attribute",
    )
}

// The suite's unprivileged identity, also used by files-io.
pub(super) const USER: u64 = 65534;

pub(super) fn as_user(test: impl FnOnce() -> CaseResult) -> CaseResult {
    match process::fork()? {
        process::ForkResult::Child => {
            let result = (|| -> CaseResult {
                Error::from_syscall(unsafe { raw::syscall1(nr::SETUID, USER) } as i64)?;
                test()
            })();
            if let Err(e) = result {
                eprintln!("non-root metadata check failed {e:?}");
                process::exit(1);
            }
            process::exit(0)
        }
        process::ForkResult::Parent(pid) => {
            let mut status = 0;
            process::waitpid(pid.raw() as i32, &mut status, 0)?;
            check(status == 0, &format!("non-root child status {status}"))
        }
    }
}

pub(super) fn user() -> CaseResult {
    fixture("owner", |path, fd| {
        Error::from_syscall(unsafe { raw::syscall3(nr::FCHOWN, fd.raw(), USER, USER) } as i64)?;
        setxattr(path, b"trusted.private", b"t", 0)?;
        fsetxattr(fd, b"security.label", b"s", 0)?;
        fixture("private", |_, private| {
            fsetxattr(private, b"user.x", b"x", 0)?;
            as_user(|| unprivileged(path, fd, private))
        })
    })
}

pub(super) fn noatime() -> CaseResult {
    fixture("noatime", |path, fd| {
        check(write(fd, b"x")? == 1, "noatime fixture write")?;
        Error::from_syscall(unsafe { raw::syscall3(nr::FCHOWN, fd.raw(), USER, USER) } as i64)?;
        check_atime(path, fd)?;
        fixture("other", |other, private| {
            Error::from_syscall(unsafe { raw::syscall2(nr::FCHMOD, private.raw(), 0o644) } as i64)?;
            as_user(|| {
                refused(
                    open(other, O_RDONLY | O_NOATIME),
                    Errno::EPERM,
                    "non-owner noatime",
                )?;
                check_atime(path, fd)
            })
        })
    })
}
