//! PTY and signal probes on arm64 macOS 27.0.1 and Linux 7.0.14 (pinned image).
#![cfg(any(target_os = "linux", target_os = "macos"))]
use bu_sys::{launch, process, screen::*, signal::*, terminal_attributes};
use std::{io, os::fd::AsFd, process::Command};

#[test]
fn screen_modes() -> io::Result<()> {
    let (_master, slave) = process::terminal_pair()?;
    let stty = |args: &[&str]| -> io::Result<_> {
        let out = Command::new("stty")
            .args(args)
            .stdin(slave.try_clone()?)
            .output()?;
        assert!(out.status.success(), "{args:?} {out:?}");
        terminal_attributes(slave.as_fd())
    };
    for (name, word, bit) in [
        ("brkint", 0, BRKINT),
        ("icrnl", 0, ICRNL),
        ("opost", 1, OPOST),
        ("onlcr", 1, ONLCR),
        ("tabs", 1, EXPAND_TABS),
        ("isig", 2, ISIG),
        ("icanon", 2, ICANON),
        ("echoe", 2, ECHOE),
        ("echok", 2, ECHOK),
        ("echonl", 2, ECHONL),
        ("echoctl", 2, ECHOCTL),
    ] {
        let a = stty(&[name])?;
        let b = stty(&[&format!("-{name}")])?;
        let changes = [
            a.c_iflag ^ b.c_iflag,
            a.c_oflag ^ b.c_oflag,
            a.c_lflag ^ b.c_lflag,
        ];
        assert_eq!(changes[word], bit, "{name}");
        assert_ne!(bit, 0);
        if name == "tabs" {
            assert_eq!(b.c_oflag & bit, bit);
        }
    }
    let t = stty(&[
        "min", "42", "time", "43", "start", "^A", "stop", "^B", "discard", "^C", "lnext", "^D",
    ])?;
    assert_eq!(
        [VMIN, VTIME, VSTART, VSTOP, VDISCARD, VLNEXT].map(|i| t.c_cc[i]),
        [42, 43, 1, 2, 3, 4]
    );
    assert_eq!(stty(&["start", "undef"])?.c_cc[VSTART], DISABLED);
    Ok(())
}

#[test]
fn job_signals() -> io::Result<()> {
    let mask = signal_mask()?;
    for (n, name) in [
        (SIGSTOP, "STOP"),
        (SIGCONT, "CONT"),
        (SIGURG, "URG"),
        (SIGTSTP, "TSTP"),
        (SIGTTIN, "TTIN"),
        (SIGTTOU, "TTOU"),
    ] {
        let out = Command::new("/bin/kill")
            .args(["-l", &n.to_string()])
            .output()?;
        assert!(out.status.success());
        assert_eq!(out.stdout.trim_ascii(), name.as_bytes());
        assert_ne!(mask & sigmask(n), 0);
    }
    let handler = || -> io::Result<_> {
        let mut action = Sigaction::default();
        sigaction(SIGINT, None, Some(&mut action))?;
        Ok(action.handler)
    };
    let saved = handler()?;
    launch::with_pager_signals(|| {
        if saved != SIG_IGN {
            assert_ne!(handler()?, saved);
        }
        Ok(())
    })?;
    assert_eq!(handler()?, saved);
    Ok(())
}
