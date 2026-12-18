//! PTY probes on arm64 macOS 27.0.1, Linux 7.0.14, and amd64 FreeBSD 15.2.
#![cfg(any(target_os = "macos", target_os = "linux", target_os = "freebsd"))]
use bu_sys::{process, set_terminal_attributes, terminal::*, terminal_attributes};
use std::{io, os::fd::AsFd};

#[test]
fn terminal_flags() -> io::Result<()> {
    let (_master, slave) = process::terminal_pair()?;
    let fd = slave.as_fd();
    let initial = terminal_attributes(fd)?;
    for (group, flags) in [CONTROL, INPUT, OUTPUT, LOCAL].into_iter().enumerate() {
        for &(key, mask) in flags {
            let mut t = initial;
            let word = &mut *[
                &mut t.c_cflag,
                &mut t.c_iflag,
                &mut t.c_oflag,
                &mut t.c_lflag,
            ][group];
            *word ^= mask;
            let selected = *word & mask;
            let field = matches!(key, "cs" | "tab" | "cr" | "nl" | "ff" | "vt" | "bs");
            let arg = match key {
                "cs" => "cs5".to_owned(),
                "tab" => {
                    t.c_oflag = (initial.c_oflag & !mask) | TAB_BITS[3];
                    "tab3".to_owned()
                }
                "cr" => "cr3".to_owned(),
                _ if field => format!("{key}1"),
                _ if selected == 0 => format!("-{key}"),
                _ => key.to_owned(),
            };
            // FreeBSD PTYs keep CREAD enabled. Check both attempts to
            // disable it against the complete, unchanged native record.
            #[cfg(target_os = "freebsd")]
            if key == "cread" {
                assert_eq!(mask, 0x800);
                assert_eq!(initial.c_cflag & mask, mask);
                set_terminal_attributes(fd, TCSANOW, &initial)?;
                assert!(std::process::Command::new("/bin/stty")
                    .arg("-cread")
                    .stdin(slave.try_clone()?)
                    .status()?
                    .success());
                assert_eq!(terminal_attributes(fd)?, initial);
                set_terminal_attributes(fd, TCSADRAIN, &t)?;
                assert_eq!(terminal_attributes(fd)?, initial);
                continue;
            }
            #[cfg(any(target_os = "macos", target_os = "freebsd"))]
            {
                set_terminal_attributes(fd, TCSANOW, &initial)?;
                let out = std::process::Command::new("/bin/stty")
                    .arg(&arg)
                    .stdin(slave.try_clone()?)
                    .output()?;
                assert!(out.status.success(), "{arg}: {out:?}");
                assert_eq!(terminal_attributes(fd)?, t, "{arg}");
            }
            set_terminal_attributes(fd, TCSANOW, &initial)?;
            set_terminal_attributes(fd, TCSADRAIN, &t)?;
            let actual = terminal_attributes(fd)?;
            #[cfg(target_os = "linux")]
            {
                assert_eq!(
                    format!(
                        "{:x}:{:x}:{:x}:{:x}",
                        actual.c_iflag, actual.c_oflag, actual.c_cflag, actual.c_lflag
                    ),
                    observed(&arg),
                    "{arg}"
                );
                // Linux PTYs keep CS8 and CREAD, and clear PARENB.
                if matches!(key, "cs" | "cread" | "parenb") {
                    assert_ne!(actual.c_cflag, t.c_cflag);
                    continue;
                }
            }
            assert_eq!(actual, t, "{arg}");
        }
    }
    set_terminal_attributes(fd, TCSAFLUSH, &initial)?;
    assert_eq!(terminal_attributes(fd)?, initial);
    Ok(())
}

// bcapture --linux, coreutils 9.7-3, stty/suite/golden/ORACLE image.
// One operand per fresh slave. Record the post-set flag words, or just
// the control word for a baud operand. No system command runs in this test.
#[cfg(target_os = "linux")]
fn observed(arg: &str) -> &'static str {
    include_str!("linux-stty.txt")
        .lines()
        .filter_map(|l| l.split_once(' '))
        .find(|(name, _)| *name == arg)
        .unwrap()
        .1
}

#[cfg(target_os = "linux")]
#[test]
fn baud_rates() -> io::Result<()> {
    let (_master, slave) = process::terminal_pair()?;
    let fd = slave.as_fd();
    let mut t = terminal_attributes(fd)?;
    for (i, rate) in RATES.iter().enumerate() {
        if i != 0 && *rate == 0 {
            continue;
        }
        let expected = u32::from_str_radix(observed(&rate.to_string()), 16).unwrap();
        assert_eq!(
            expected & BAUD,
            if i < 16 {
                i as u32
            } else {
                0x1000 | (i as u32 - 16)
            }
        );
        t.c_cflag = (t.c_cflag & !BAUD) | (expected & BAUD);
        set_terminal_attributes(fd, TCSANOW, &t)?;
        assert_eq!(terminal_attributes(fd)?.c_cflag, expected, "{rate}");
    }
    Ok(())
}

#[test]
fn control_slots() -> io::Result<()> {
    let (_master, slave) = process::terminal_pair()?;
    let fd = slave.as_fd();
    let mut t = terminal_attributes(fd)?;
    // stty/suite's chars capture assigns ^A through ^O, min 9, and time 7.
    let slots = [
        cc::VINTR,
        cc::VQUIT,
        cc::VERASE,
        cc::VKILL,
        cc::VEOF,
        cc::VEOL,
        cc::VEOL2,
        cc::VSTART,
        cc::VSTOP,
        cc::VSUSP,
        cc::VREPRINT,
        cc::VWERASE,
        cc::VLNEXT,
        cc::VDISCARD,
        cc::VMIN,
        cc::VTIME,
    ];
    for (slot, value) in slots
        .into_iter()
        .zip([1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 15, 9, 7])
    {
        t.c_cc[slot] = value;
    }
    #[cfg(target_os = "linux")]
    {
        t.c_cc[cc::VSWTC] = 8;
        assert_eq!(
            t.c_cc[..17],
            [1, 2, 3, 4, 5, 7, 9, 8, 9, 10, 11, 6, 12, 15, 13, 14, 7]
        );
    }
    #[cfg(target_os = "macos")]
    {
        t.c_cc[cc::VDSUSP] = 8;
        t.c_cc[cc::VSTATUS] = 20;
        // /bin/stty NAME '*' placed 42 in each named slot in turn.
        assert_eq!(
            t.c_cc[..19],
            [5, 6, 7, 3, 13, 4, 12, 255, 1, 2, 11, 8, 9, 10, 14, 15, 9, 7, 20]
        );
    }
    #[cfg(target_os = "freebsd")]
    {
        let mut expected = t;
        expected.c_cc[cc::VDSUSP] = 8;
        expected.c_cc[cc::VSTATUS] = 20;
        set_terminal_attributes(fd, TCSANOW, &t)?;
        assert!(std::process::Command::new("/bin/stty")
            .args(["dsusp", "^H", "status", "^T"])
            .stdin(slave.try_clone()?)
            .status()?
            .success());
        assert_eq!(terminal_attributes(fd)?, expected);
    }
    set_terminal_attributes(fd, TCSANOW, &t)?;
    assert_eq!(terminal_attributes(fd)?.c_cc, t.c_cc);
    Ok(())
}

#[test]
fn no_controlling_tty() -> io::Result<()> {
    use std::{
        fs::File,
        os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
        process::Command,
    };
    if let Some(path) = std::env::var_os("NOCTTY_SLAVE") {
        let tty = File::options()
            .read(true)
            .write(true)
            .custom_flags(O_NOCTTY)
            .open(&path)?;
        assert!(bu_sys::isatty(tty.as_fd()));
        assert!(File::open("/dev/tty").is_err());
        return Ok(());
    }
    let (_master, slave) = process::terminal_pair()?;
    let name = bu_sys::identity::session::terminal_name(slave.as_raw_fd()).unwrap();
    let mut child = Command::new(std::env::current_exe()?);
    child
        .args(["--exact", "no_controlling_tty"])
        .env("NOCTTY_SLAVE", std::path::Path::new("/dev").join(name));
    bu_sys::launch::new_session(&mut child, false);
    assert!(child.status()?.success());
    Ok(())
}
