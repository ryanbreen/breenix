//! Linux ABI probes run unprivileged in the pinned replay image.
#![cfg(target_os = "linux")]
use bu_sys::{launch, process, signal::*, terminal::*, Resource};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd},
    process::Command,
    time::Duration,
};

fn stty(slave: &File, args: &[&str]) -> io::Result<Vec<u8>> {
    let result = Command::new("/usr/bin/stty")
        .args(args)
        .stdin(slave.try_clone()?)
        .output()?;
    assert!(result.status.success(), "{:?}", result.stderr);
    Ok(result.stdout)
}

#[test]
fn terminal_modes() -> io::Result<()> {
    let (master, slave) = process::terminal_pair()?;
    let fd = slave.as_fd();
    assert!(bu_sys::isatty(fd));
    let size = Winsize {
        ws_row: 37,
        ws_col: 113,
        ws_xpixel: 801,
        ws_ypixel: 503,
    };
    set_window_size(master.as_fd(), &size)?;
    assert_eq!(stty(&slave, &["size"])?, b"37 113\n");
    assert_eq!(window_size(fd)?, size);
    stty(
        &slave,
        &[
            "echo", "istrip", "igncr", "inlcr", "brkint", "parmrk", "opost", "icanon", "eof", "^B",
            "erase", "^H",
        ],
    )?;
    let mut t = bu_sys::terminal_attributes(fd)?;
    let encoded = stty(&slave, &["-g"])?;
    // stty -g prints four flag words followed by the control characters.
    assert_eq!(encoded.split(|b| *b == b':').count(), 4 + cc::NCCS);
    assert_ne!(t.c_lflag & lflag::ECHO, 0);
    assert_eq!((t.c_cc[cc::VEOF], t.c_cc[cc::VERASE]), (2, 8));
    cfmakeraw(&mut t);
    bu_sys::set_terminal_attributes(fd, TCSANOW, &t)?;
    let modes = stty(&slave, &["-a"])?;
    for mode in [
        "-echo", "-istrip", "-igncr", "-inlcr", "-brkint", "-parmrk", "-opost", "-icanon",
    ] {
        assert!(
            modes
                .split(|b| b.is_ascii_whitespace() || *b == b';')
                .any(|w| w == mode.as_bytes()),
            "{mode}"
        );
    }
    assert_eq!(bu_sys::terminal_attributes(fd)?, t);
    Ok(())
}

#[test]
fn child_terminal_and_limits() -> io::Result<()> {
    if let Some(fd) = std::env::var_os("PAIR_MASTER") {
        assert!(!std::path::Path::new("/proc/self/fd").join(fd).exists());
        assert!(bu_sys::isatty(File::open("/dev/tty")?.as_fd()));
        let limits = std::fs::read_to_string("/proc/self/limits")?;
        for (name, cap) in [
            ("Max cpu time", 17),
            ("Max file size", 12345),
            ("Max processes", 71),
            ("Max address space", 268435456),
        ] {
            let row = limits
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .unwrap();
            assert_eq!(
                row.split_whitespace().take(2).collect::<Vec<_>>(),
                [cap.to_string(), cap.to_string()]
            );
        }
        return Ok(());
    }
    let (master, slave) = process::terminal_pair()?;
    let mut child = Command::new(std::env::current_exe()?);
    child
        .args(["--exact", "child_terminal_and_limits"])
        .env("PAIR_MASTER", master.as_raw_fd().to_string())
        .stdout(slave);
    bu_sys::prepare_case_child(
        &mut child,
        &[
            (Resource::CpuSeconds, 17),
            (Resource::FileSize, 12345),
            (Resource::ProcessCount, 71),
            (Resource::AddressSpace, 268435456),
        ],
    );
    launch::controlling_stdout(&mut child);
    assert!(child.status()?.success());
    Ok(())
}

#[test]
fn notifications() -> io::Result<()> {
    for (sig, name) in [
        (SIGHUP, "HUP"),
        (SIGINT, "INT"),
        (SIGQUIT, "QUIT"),
        (SIGKILL, "KILL"),
        (SIGUSR1, "USR1"),
        (SIGPIPE, "PIPE"),
        (SIGALRM, "ALRM"),
        (SIGTERM, "TERM"),
        (SIGCHLD, "CHLD"),
        (SIGXCPU, "XCPU"),
        (SIGXFSZ, "XFSZ"),
        (SIGWINCH, "WINCH"),
    ] {
        let result = Command::new("/bin/kill")
            .arg("-l")
            .arg(sig.to_string())
            .output()?;
        assert!(result.status.success());
        assert_eq!(result.stdout.trim_ascii(), name.as_bytes());
    }
    extern "C" fn mark(_: i32) {
        FIRED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    static FIRED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let mut action = Sigaction::new(mark);
    action.mask = sigmask(SIGINT);
    let mut old = Sigaction::default();
    sigaction(SIGUSR1, Some(&action), Some(&mut old))?;
    let mut installed = Sigaction::default();
    sigaction(SIGUSR1, None, Some(&mut installed))?;
    assert_eq!(
        (installed.handler, installed.mask),
        (action.handler, action.mask)
    );
    let mut set = SignalSet::default();
    set.insert(Signal::USR1);
    let saved = set.block()?;
    extern "C" {
        fn raise(sig: i32) -> i32;
    }
    // This thread just blocked the notification.
    // SAFETY: raise(3) takes one integer. Std cannot send a signal.
    assert_eq!(unsafe { raise(SIGUSR1) }, 0);
    let wait = || launch::wait_signal(sigmask(SIGUSR1), Some(Duration::ZERO));
    assert_eq!(wait()?, Some(SIGUSR1));
    assert_eq!(wait()?, None);
    saved.restore()?;
    assert_eq!(SignalSet::current()?, saved);
    // This runs the installed handler.
    // SAFETY: raise(3) takes one integer. Std cannot send a signal.
    assert_eq!(unsafe { raise(SIGUSR1) }, 0);
    sigaction(SIGUSR1, Some(&old), None)?;
    assert!(FIRED.load(std::sync::atomic::Ordering::Relaxed));
    Ok(())
}

#[test]
fn recorder_io() -> io::Result<()> {
    let (mut master, mut slave) = process::terminal_pair()?;
    let (mut reader, mut writer) = io::pipe()?;
    let poll = |input| poll_terminal(master.as_fd(), input, input.is_none(), 0);
    assert_eq!(poll(Some(reader.as_fd()))?, (false, false, false));
    writer.write_all(b"x")?;
    assert_eq!(poll(Some(reader.as_fd()))?, (false, false, true));
    slave.write_all(b"\xff")?;
    // Wait for the line discipline to deliver the byte before checking both events.
    assert_eq!(
        poll_terminal(master.as_fd(), None, false, 1000)?,
        (true, false, false)
    );
    assert_eq!(poll(None)?, (true, true, false));
    reader.read_exact(&mut [0])?;
    let mut buf = [0];
    master.read_exact(&mut buf)?;
    assert_eq!(buf, [0xff]);
    drop(slave);
    let err = master.read(&mut buf).unwrap_err();
    assert_eq!(err.raw_os_error(), Some(5));
    assert!(pty_closed(&err));
    Ok(())
}
