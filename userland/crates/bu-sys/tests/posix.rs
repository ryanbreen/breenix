//! Black-box probes. Run with the guard on macOS, or in the Linux container.
use bu_sys::{Access, OpenFlags};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::{
            fs::{symlink, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            process::ExitStatusExt,
        },
    },
    process::Command,
};

#[test]
fn files() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("bu-flags-{}", std::process::id()));
    fs::create_dir(&root)?;
    let file = root.join("plain");
    let link = root.join("link");
    let fifo = root.join("pipe");
    fs::write(&file, b"bytes")?;
    symlink("plain", &link)?;
    let open = |path: &std::path::Path, flags: u32| {
        File::options()
            .read(true)
            .custom_flags(flags as i32)
            .open(path)
    };
    assert_eq!(
        open(&file, OpenFlags::DIRECTORY).unwrap_err().kind(),
        io::ErrorKind::NotADirectory
    );
    open(&root, OpenFlags::DIRECTORY)?;
    symlink("loop", root.join("loop"))?;
    let nofollow = open(&link, OpenFlags::NOFOLLOW).unwrap_err().raw_os_error();
    let cycle = File::open(root.join("loop")).unwrap_err().raw_os_error();
    #[cfg(not(target_os = "freebsd"))]
    assert_eq!(nofollow, cycle);
    #[cfg(target_os = "freebsd")]
    {
        // FreeBSD open(2): O_NOFOLLOW on a final symlink fails with EMLINK,
        // and a symlink loop fails with ELOOP. intro(2) numbers EMLINK 31.
        const EMLINK: i32 = 31;
        assert_eq!(nofollow, Some(EMLINK));
        assert_eq!(cycle, Some(bu_sys::errno::ELOOP));
    }
    open(&file, OpenFlags::NOFOLLOW)?;
    bu_sys::make_node(&fifo, bu_sys::S_IFIFO | 0o600, 0)?;
    assert!(fs::metadata(&fifo)?.file_type().is_fifo());
    assert_eq!(fs::metadata(&fifo)?.mode() & 0o170000, bu_sys::S_IFIFO);
    assert_eq!(
        fs::metadata("/dev/null")?.mode() & 0o170000,
        bu_sys::S_IFCHR
    );
    assert!(bu_sys::mode_string(bu_sys::S_IFBLK).starts_with('b'));
    for (path, kind) in [(&root, 'd'), (&link, 'l'), (&file, '-')] {
        let status = bu_sys::Status {
            st_mode: fs::symlink_metadata(path)?.mode(),
            ..Default::default()
        };
        assert_eq!(
            (status.is_dir(), status.is_symlink(), status.is_file()),
            (kind == 'd', kind == 'l', kind == '-')
        );
    }
    // A writer with no reader would block without NONBLOCK.
    assert!(File::options()
        .write(true)
        .custom_flags(OpenFlags::NONBLOCK as i32)
        .open(&fifo)
        .is_err());
    let mut reader = open(&fifo, OpenFlags::NONBLOCK)?;
    let _writer = File::options().write(true).open(&fifo)?;
    assert_eq!(
        reader.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    let name = file.as_os_str().as_encoded_bytes();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
    bu_sys::check_access(name, Access::READ | Access::WRITE)?;
    assert!(bu_sys::check_access(name, Access::EXECUTE).is_err());
    if bu_sys::user_ids().1 != 0 {
        fs::set_permissions(&file, fs::Permissions::from_mode(0o400))?;
        bu_sys::check_access(name, Access::READ)?;
        assert!(bu_sys::check_access(name, Access::WRITE).is_err());
    }
    assert!(bu_sys::check_access(b"a\0b", Access::READ).is_err());
    assert_eq!(fs::metadata(&file)?.uid(), bu_sys::user_ids().1);
    #[cfg(not(target_os = "freebsd"))]
    assert_eq!(fs::metadata(&file)?.gid(), bu_sys::effective_gid());
    // FreeBSD open(2): "When a new file is created, it is assigned the
    // group of the directory which contains it."
    #[cfg(target_os = "freebsd")]
    assert_eq!(fs::metadata(&file)?.gid(), fs::metadata(&root)?.gid());
    fs::remove_dir_all(root)
}

#[test]
fn timestamps() -> io::Result<()> {
    if let Some(leaf) = std::env::var_os("BU_TIMES") {
        return bu_sys::set_file_times(
            leaf.as_ref(),
            (1234567890, 123456789),
            (1234567891, 987654321),
            false,
        );
    }
    let dir = std::env::temp_dir();
    let leaf = format!("bu-times-{}", std::process::id());
    let file = dir.join(&leaf);
    let link = file.with_extension("link");
    let f = File::create_new(&file)?;
    symlink(&file, &link)?;
    let a = (1234567890, 123456789);
    let b = (1234567891, 987654321);
    let stamp = |path: &std::path::Path| -> io::Result<_> {
        let m = fs::symlink_metadata(path)?;
        Ok(((m.atime(), m.atime_nsec()), (m.mtime(), m.mtime_nsec())))
    };
    // Relative names exercise AT_FDCWD. Use a child to isolate its cwd.
    let mut child = Command::new(std::env::current_exe()?);
    bu_sys::child_directory(&mut child, File::open(&dir)?);
    assert!(child
        .env("BU_TIMES", &leaf)
        .args(["--exact", "timestamps"])
        .status()?
        .success());
    assert_eq!(stamp(&file)?, (a, b));
    let name = std::ffi::CString::new(format!("{leaf}.link"))?;
    bu_sys::set_link_times_at(
        File::open(dir)?.as_fd(),
        &name,
        bu_sys::Timespec {
            tv_sec: b.0,
            tv_nsec: b.1,
        },
    )?;
    assert_eq!(stamp(&link)?, (b, b));
    assert_eq!(stamp(&file)?, (a, b));
    use std::os::fd::AsRawFd;
    bu_sys::datetime::set_fd_times(f.as_raw_fd(), b, a)?;
    assert_eq!(stamp(&file)?, (b, a));
    fs::remove_file(link)?;
    fs::remove_file(file)
}

#[test]
fn scratch_cleanup() -> io::Result<()> {
    if let Some(path) = std::env::var_os("BU_RUN") {
        let (_run, _file) = bu_sys::ScratchFile::create(path.into())?;
        bu_sys::process::kill(std::process::id() as i32, bu_sys::signal::SIGTERM)?;
        panic!("SIGTERM returned");
    }
    let path = std::env::temp_dir().join(format!("bu-run-{}", std::process::id()));
    let status = Command::new(std::env::current_exe()?)
        .env("BU_RUN", &path)
        .args(["--exact", "scratch_cleanup"])
        .status()?;
    assert_eq!(status.signal(), Some(bu_sys::signal::SIGTERM));
    assert!(!path.try_exists()?);
    Ok(())
}

#[test]
fn process_and_descriptors() -> io::Result<()> {
    if std::env::var_os("BU_CLOSED").is_some() {
        let error = bu_sys::stdout_ready().unwrap_err();
        extern "C" {
            fn close(fd: i32) -> i32;
        }
        // SAFETY: -1 is not a valid descriptor, so no owner loses a descriptor.
        // Std cannot close a number.
        assert_eq!(unsafe { close(-1) }, -1);
        assert_eq!(
            error.raw_os_error(),
            io::Error::last_os_error().raw_os_error()
        );
        return Ok(());
    }
    use std::os::unix::process::CommandExt;
    let mut closed = Command::new(std::env::current_exe()?);
    closed
        .env("BU_CLOSED", "1")
        .args(["--exact", "process_and_descriptors"]);
    // SAFETY: the callback makes one close system call in the child, where no
    // Rust object uses the descriptor before exec. Std cannot start a child
    // with a closed stdout.
    unsafe {
        closed.pre_exec(|| {
            extern "C" {
                fn close(fd: i32) -> i32;
            }
            if close(1) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    assert!(closed.status()?.success());
    bu_sys::stdout_ready()?;
    let pid = std::process::id() as i32;
    bu_sys::process::kill(pid, 0)?;
    assert!(!bu_sys::process_gone(pid));
    let (mut r, mut w) = io::pipe()?;
    bu_sys::nonblocking(r.as_fd())?;
    assert_eq!(
        r.read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    w.write_all(b"x")?;
    assert_eq!(r.read(&mut [0])?, 1);
    assert!(!bu_sys::isatty(r.as_fd()));
    assert!(!bu_sys::isatty_fd(u32::MAX));
    // Cross-built probes travel with the helper. The build machine's
    // absolute Cargo path is not a path on the FreeBSD guest.
    #[cfg(target_os = "freebsd")]
    let helper = std::env::current_exe()?.parent().unwrap().join("../bu-sys");
    #[cfg(not(target_os = "freebsd"))]
    let helper = env!("CARGO_BIN_EXE_bu-sys");
    let status = Command::new(helper).arg("pipe").status()?;
    assert_eq!(status.signal(), Some(bu_sys::signal::SIGPIPE));
    let exe = std::env::current_exe()?;
    let lock = File::open(&exe)?;
    bu_sys::lock_exclusive(lock.as_fd())?;
    assert_eq!(
        bu_sys::lock_exclusive(File::open(&exe)?.as_fd())
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    let mut child = Command::new(exe)
        .arg("--list")
        .stdout(std::process::Stdio::null())
        .spawn()?;
    assert!(child.wait()?.success());
    assert!(bu_sys::process_gone(child.id() as i32));
    Ok(())
}

#[test]
fn random_fills_requested_slice() -> io::Result<()> {
    let mut bytes = [0xa5; 34];
    assert_eq!(bu_sys::random_bytes(&mut bytes[1..33])?, 32);
    assert_eq!((bytes[0], bytes[33]), (0xa5, 0xa5));
    assert_ne!(&bytes[1..17], &bytes[17..33]);
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
#[test]
fn dispositions() -> io::Result<()> {
    use bu_sys::signal::*;
    for (number, name) in [
        (SIGHUP, "HUP"),
        (SIGINT, "INT"),
        (SIGQUIT, "QUIT"),
        (SIGKILL, "KILL"),
        (SIGPIPE, "PIPE"),
        (SIGALRM, "ALRM"),
        (SIGTERM, "TERM"),
        (SIGCHLD, "CHLD"),
        (SIGXCPU, "XCPU"),
        (SIGXFSZ, "XFSZ"),
    ] {
        let result = Command::new("/bin/kill")
            .arg("-l")
            .arg(number.to_string())
            .output()?;
        assert!(result.status.success());
        assert_eq!(result.stdout.trim_ascii(), name.as_bytes());
    }
    Ok(())
}

#[cfg(target_os = "freebsd")]
#[test]
fn native_queries_and_scan_error() -> io::Result<()> {
    use bu_sys::{Signal, SignalSet};
    let before = SignalSet::current()?;
    let mut scanned = false;
    let error = bu_sys::wait_for_child::<()>(|| {
        scanned = true;
        Err(io::ErrorKind::Unsupported.into())
    })
    .unwrap_err();
    assert!(scanned);
    assert_eq!(SignalSet::current()?, before);
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    // PU3-G0 made the terminal and signal-mask queries native.
    let (_master, slave) = bu_sys::process::terminal_pair()?;
    bu_sys::terminal_attributes(slave.as_fd())?;
    let error = bu_sys::terminal_attributes(File::open("/")?.as_fd()).unwrap_err();
    assert_eq!(error.raw_os_error(), Some(bu_sys::errno::ENOTTY));
    let mut set = SignalSet::default();
    set.insert(Signal::USR1);
    let saved = set.block()?;
    let blocked = SignalSet::current();
    saved.restore()?;
    assert!(blocked?.contains(Signal::USR1));
    assert_eq!(SignalSet::current()?, saved);
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn errno_ipc() {
    // A concurrent IPC_RMID has no deterministic std trigger.
    let e = io::Error::from_raw_os_error(bu_sys::errno::EIDRM);
    assert!(e.to_string().starts_with("Identifier removed"));
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn signal_error_name() {
    use bu_sys::signal::{sigaction, Sigaction};
    // Query an invalid signal number without installing a handler (sigaction(2)).
    let error = sigaction(0, None, Some(&mut Sigaction::default())).unwrap_err();
    assert_eq!(bu_sys::errno_name(&error), "EINVAL");
}

// open(2), chown(2), ioctl(2), and stat(2). Run unprivileged.
#[test]
fn errno_files() -> io::Result<()> {
    use bu_sys::errno::*;
    let root = std::env::temp_dir().join(format!("bu-errno-{}", std::process::id()));
    fs::create_dir(&root)?;
    let link = root.join("loop");
    symlink("loop", &link)?;
    let fifo = root.join("fifo");
    bu_sys::make_node(&fifo, bu_sys::S_IFIFO | 0o600, 0)?;
    let writer = File::options()
        .write(true)
        .custom_flags(OpenFlags::NONBLOCK as i32)
        .open(fifo)
        .unwrap_err();
    let cycle = File::open(link).unwrap_err();
    #[cfg(not(target_os = "freebsd"))]
    let terminal = bu_sys::terminal::window_size(File::open(&root)?.as_fd()).unwrap_err();
    #[cfg(target_os = "freebsd")]
    let terminal = {
        // window_size is deferred here. isatty(3) also reports ENOTTY.
        use std::os::fd::AsRawFd;
        let file = File::open(&root)?;
        assert!(!bu_sys::isatty_fd(file.as_raw_fd() as u32));
        io::Error::last_os_error()
    };
    let owner = std::os::unix::fs::chown(&root, Some(0), None).unwrap_err();
    fs::remove_dir_all(root)?;
    assert_eq!(writer.raw_os_error(), Some(ENXIO));
    assert_eq!(cycle.raw_os_error(), Some(ELOOP));
    assert_eq!(terminal.raw_os_error(), Some(ENOTTY));
    assert_eq!(owner.raw_os_error(), Some(EPERM));
    Ok(())
}

// Device failures lack a portable std trigger. Ask std to decode the
// candidate numbers independently of bu-diag on each host.
#[test]
fn errno_devices() {
    use bu_sys::errno::*;
    let description = |code| {
        io::Error::from_raw_os_error(code)
            .to_string()
            .to_ascii_lowercase()
    };
    let io = description(EIO);
    assert!(io.starts_with("i/o error") || io.starts_with("input/output error"));
    let device = description(ENODEV);
    assert!(
        device.starts_with("no such device")
            || device.starts_with("operation not supported by device")
    );
    #[cfg(target_os = "macos")]
    assert!(description(ENOTSUP).starts_with("operation not supported"));
}
