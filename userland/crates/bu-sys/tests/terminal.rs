//! Native probes on private PTYs. macOS 27.0.1 (26A434), arm64.
#![cfg(any(target_os = "macos", target_os = "freebsd"))]
use std::io::{self, IsTerminal, Read, Write};

#[test]
fn terminal_pair() -> io::Result<()> {
    let (mut master, mut slave) = bu_sys::process::terminal_pair()?;
    assert!(slave.is_terminal());
    slave.write_all(b"p\xff")?;
    let mut buf = [0; 2];
    master.read_exact(&mut buf)?;
    assert_eq!(buf, *b"p\xff");
    Ok(())
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
mod bsd {
    use super::*;
    use bu_sys::{
        launch, process, set_terminal_attributes, signal::*, terminal::*, terminal_attributes,
    };
    use std::{fs::File, os::fd::AsFd, process::Command, time::Duration};

    fn stty(file: &File, args: &[&str]) -> io::Result<Vec<u8>> {
        let out = Command::new("/bin/stty")
            .args(args)
            .stdin(file.try_clone()?)
            .output()?;
        assert!(out.status.success(), "{out:?}");
        Ok(out.stdout)
    }

    #[test]
    fn modes() -> io::Result<()> {
        let (_, slave) = &process::terminal_pair()?;
        let fd = slave.as_fd();
        stty(
            slave,
            &["9600", "echo", "eof", "^E", "icanon", "icrnl", "opost"],
        )?;
        let saved = terminal_attributes(fd)?;
        assert_eq!((saved.c_ispeed, saved.c_ospeed), (9600, 9600));
        assert_eq!(saved.c_cc[cc::VEOF], 5);
        stty(slave, &["-echo"])?;
        let mut modes = saved;
        modes.c_lflag &= !lflag::ECHO;
        assert_ne!(saved, modes);
        assert_eq!(terminal_attributes(fd)?, modes);
        stty(slave, &["echoe", "echok", "ignbrk"])?;
        modes = terminal_attributes(fd)?;
        assert_eq!(
            modes.c_lflag & (lflag::ECHOE | lflag::ECHOK),
            lflag::ECHOE | lflag::ECHOK
        );
        assert_ne!(modes.c_iflag & iflag::IGNBRK, 0);
        assert_ne!(modes.c_lflag & lflag::ICANON, 0);
        cfmakeraw(&mut modes)?;
        assert_eq!(
            modes.c_lflag & (lflag::ECHOE | lflag::ECHOK),
            lflag::ECHOE | lflag::ECHOK
        );
        assert_eq!(modes.c_iflag & iflag::IGNBRK, 0);
        set_terminal_attributes(fd, TCSANOW, &modes)?;
        let out = stty(slave, &["-a"])?;
        for flag in ["-icanon", "-echo", "-icrnl", "-opost"] {
            assert!(
                std::str::from_utf8(&out)
                    .unwrap()
                    .split_ascii_whitespace()
                    .any(|s| s.trim_end_matches(';') == flag),
                "{out:?}"
            );
        }
        for action in [TCSADRAIN, TCSAFLUSH] {
            set_terminal_attributes(fd, action, &saved)?;
            assert_eq!(terminal_attributes(fd)?, saved);
        }
        Ok(())
    }

    #[test]
    fn session_size() -> io::Result<()> {
        let (master, slave) = process::terminal_pair()?;
        let w = Winsize {
            ws_row: 31,
            ws_col: 103,
            ws_xpixel: 91,
            ws_ypixel: 72,
        };
        set_window_size(master.as_fd(), &w)?;
        assert_eq!(window_size(slave.as_fd())?, w);
        assert_eq!(bu_sys::terminal_columns(slave.as_fd()), Some(103));
        assert_eq!(stty(&slave, &["size"])?, b"31 103\n");
        let mut cmd = Command::new("/bin/stty");
        cmd.args(["-f", "/dev/tty", "size"]).stdin(slave);
        launch::new_session(&mut cmd, true);
        let out = cmd.output()?;
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"31 103\n");
        Ok(())
    }

    #[test]
    fn readiness() -> io::Result<()> {
        let (mut master, mut slave) = process::terminal_pair()?;
        let (read, mut write) = io::pipe()?;
        let poll = |write| poll_terminal(master.as_fd(), Some(read.as_fd()), write, 0);
        assert_eq!(poll(true)?, (false, true, false));
        write.write_all(b"i")?;
        slave.write_all(b"o")?;
        let ready = poll(false)?;
        assert_eq!(ready, (true, false, true));
        master.read_exact(&mut [0])?;
        Ok(())
    }

    #[test]
    fn masks_and_actions() -> io::Result<()> {
        use std::sync::atomic::{AtomicI32, Ordering};
        static CAUGHT: AtomicI32 = AtomicI32::new(0);
        extern "C" fn catch(n: i32) {
            CAUGHT.store(n, Ordering::Relaxed);
        }
        extern "C" {
            fn raise(n: i32) -> i32;
        }
        for (n, name) in [(SIGUSR1, "USR1"), (SIGWINCH, "WINCH")] {
            let out = Command::new("/bin/kill")
                .args(["-l", &n.to_string()])
                .output()?;
            assert_eq!(out.stdout.trim_ascii(), name.as_bytes());
        }
        let mut set = SignalSet::default();
        set.insert(Signal::USR1);
        let saved = set.block()?;
        let current = SignalSet::current()?;
        assert!(current.contains(Signal::USR1));
        let mut old = Sigaction::default();
        let action = Sigaction {
            mask: sigmask(SIGWINCH),
            ..Sigaction::new(catch)
        };
        sigaction(SIGUSR1, Some(&action), Some(&mut old))?;
        let mut readback = Sigaction::default();
        sigaction(SIGUSR1, None, Some(&mut readback))?;
        assert_eq!(readback.mask, action.mask);
        assert_eq!(readback.handler, action.handler);
        // This thread blocks and catches the signal.
        // SAFETY: raise(3) takes one integer. Std cannot send a signal.
        assert_eq!(unsafe { raise(SIGUSR1) }, 0);
        assert_eq!(
            launch::wait_signal(sigmask(SIGUSR1), Some(Duration::ZERO))?,
            Some(SIGUSR1)
        );
        assert_eq!(
            launch::wait_signal(sigmask(SIGUSR1), Some(Duration::ZERO))?,
            None
        );
        assert_eq!(CAUGHT.load(Ordering::Relaxed), 0);
        // Deliver the second notification through sigsuspend.
        // SAFETY: raise(3) takes one integer. Std cannot send a signal.
        assert_eq!(unsafe { raise(SIGUSR1) }, 0);
        assert_eq!(
            current.suspend_without(set).unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(CAUGHT.load(Ordering::Relaxed), SIGUSR1);
        sigaction(SIGUSR1, Some(&old), None)?;
        sigprocmask(SIG_UNBLOCK, Some(&sigmask(SIGUSR1)), None)?;
        assert!(!SignalSet::current()?.contains(Signal::USR1));
        saved.restore()?;
        assert_eq!(SignalSet::current()?, saved);
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn child_notification() -> io::Result<()> {
        let mut exited = None;
        let status = bu_sys::wait_for_child(|| {
            if let Some(status) = exited.take() {
                return Ok(Some(status));
            }
            // Force exit after registration and before the first wait.
            exited = Some(Command::new("/usr/bin/true").status()?);
            Ok(None)
        })?;
        assert!(status.success());
        Ok(())
    }
}
