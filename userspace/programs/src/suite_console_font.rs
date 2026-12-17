//! Contract §§1.5 and 3. Each mutating probe saves and restores its inputs.
use super::super::{oracle, shown_display};
use super::*;
use libbreenix::{console_font::*, gpu};
use std::process::Command;

fn object<T>(tty: &Term, request: u64, value: &mut T) -> Verdict {
    tty.ok(
        &format!("ioctl {request:#x}"),
        request,
        value as *mut T as u64,
    )
    .map(drop)
}

fn read_font(tty: &Term) -> Verdict<(u16, Vec<u8>)> {
    let mut bytes = vec![0u8; 512 * 32];
    let mut desc = ConsoleFontDesc {
        charcount: 512,
        chardata: bytes.as_mut_ptr() as u64,
        ..Default::default()
    };
    object(tty, GIO_FONTX, &mut desc)?;
    require(desc.charcount <= 512, "GIO_FONTX count overflow")?;
    bytes.truncate(usize::from(desc.charcount) * 32);
    Ok((desc.charheight, bytes))
}

fn load(tty: &Term, height: u16, data: &[u8]) -> Verdict {
    if height == 0 {
        tty.ok("VT_FONTRESET", VT_FONTRESET, 0).map(drop)
    } else {
        object(
            tty,
            PIO_FONTX,
            &mut ConsoleFontDesc {
                charcount: (data.len() / 32) as u16,
                charheight: height,
                chardata: data.as_ptr() as u64,
                padding: 0,
            },
        )
    }
}

fn read_map(tty: &Term) -> Verdict<Vec<[u16; 2]>> {
    let mut data = vec![[0u16; 2]; u16::MAX as usize];
    let mut desc = UnimapDesc {
        entry_ct: u16::MAX,
        entries: data.as_mut_ptr() as u64,
        ..Default::default()
    };
    object(tty, GIO_UNIMAP, &mut desc)?;
    data.truncate(usize::from(desc.entry_ct));
    Ok(data)
}

fn put_map(tty: &Term, data: &[[u16; 2]]) -> Verdict {
    if data.is_empty() {
        object(tty, PIO_UNIMAPCLR, &mut UnimapInit::default())
    } else {
        object(
            tty,
            PIO_UNIMAP,
            &mut UnimapDesc {
                entry_ct: data.len() as u16,
                entries: data.as_ptr() as u64,
                ..Default::default()
            },
        )
    }
}

fn with_font(run: impl FnOnce(&Term) -> Verdict) -> Verdict {
    let tty = Term::vt(1)?;
    let saved = read_font(&tty)?;
    let map = read_map(&tty)?;
    let size = tty.winsize()?;
    let result = run(&tty);
    load(&tty, saved.0, &saved.1)?;
    put_map(&tty, &map)?;
    require(
        read_font(&tty)? == saved && read_map(&tty)? == map && tty.winsize()? == size,
        "font, map, or geometry restoration failed",
    )?;
    result
}

fn check_screen(tty: &Term) -> Verdict {
    let text = screen_check()?;
    oracle(&text)?;
    let shown = shown_display(&text)?;
    let [rows, cols, x, y] = tty.winsize()?;
    require(
        shown.grid == (usize::from(cols), usize::from(rows))
            && shown.cell == (usize::from(x / cols), usize::from(y / rows)),
        "check and TIOCGWINSZ disagree",
    )?;
    let header = std::fs::read("/dev/vcsa1").map_err(|e| e.to_string())?;
    require(
        header.starts_with(&[rows as u8, cols as u8])
            && header.len() == 4 + 2 * usize::from(rows) * usize::from(cols),
        "stale vcsa header",
    )
}

pub fn font_resize() -> CaseResult {
    measured(|| {
        with_font(|tty| {
            let old = tty.winsize()?;
            let ready = Gate::new()?;
            let mut child = Child::spawn(|| {
                libbreenix::process::setsid().map_err(|e| e.to_string())?;
                let other = Term::vt(3)?;
                other.ok("TIOCSCTTY", TIOCSCTTY, 0)?;
                INTERRUPTS.store(0, Ordering::SeqCst);
                handle(signal::SIGWINCH, on_interrupt)?;
                ready.open();
                require(
                    signalled(&INTERRUPTS, 1, 5000),
                    "tty3 did not receive SIGWINCH",
                )
            })?;
            ready.wait(3000, "tty3 foreground group")?;
            tty.write(b"\r\nKC-font")?;
            let data: Vec<u8> = (0..512 * 32).map(|n| (n ^ (n >> 8)) as u8).collect();
            load(tty, 12, &data)?;
            child.finish(6000)?;
            require(read_font(tty)? == (12, data), "FONTX read-back")?;
            let new = tty.winsize()?;
            require(
                old[0] != new[0] && old[1] != new[1] && new[2] == new[1] * 8,
                "font did not resize both axes",
            )?;
            for n in 2..=6 {
                require(
                    Term::vt(n)?.winsize()? == new,
                    &format!("tty{n} stale geometry"),
                )?;
            }
            require(vcs_has(1, "KC-font")?, "text lost across resize")?;
            check_screen(tty)
        })
    })
}

pub fn unicode_map() -> CaseResult {
    measured(|| {
        with_font(|tty| {
            let mut bytes = vec![0; 512 * 32];
            bytes[511 * 32] = 0x81;
            load(tty, 16, &bytes)?;
            require(read_map(tty)?.is_empty(), "font load retained an old map")?;
            let pairs = [[65, 511], [0x2603, 511]];
            put_map(tty, &pairs)?;
            require(read_map(tty)? == pairs, "Unicode map read-back")?;
            tty.write("\r\nA☃".as_bytes())?;
            check_screen(tty)?;
            put_map(tty, &[])?;
            require(read_map(tty)?.is_empty(), "PIO_UNIMAPCLR retained entries")
        })
    })
}

pub fn font_reset() -> CaseResult {
    measured(|| {
        with_font(|tty| {
            let old = tty.winsize()?;
            load(tty, 32, &vec![0x18; 256 * 32])?;
            load(tty, 0, &[])?;
            require(
                read_font(tty)? == (0, Vec::new()) && tty.winsize()? == old,
                "Noto reset",
            )?;
            check_screen(tty)
        })
    })
}

pub fn text_mode() -> CaseResult {
    measured(|| {
        let tty = Term::vt(1)?;
        let (rc, modes) = gpu::modes();
        require(
            rc == 0 && modes.owner_depth == 0,
            "MODES without console ownership",
        )?;
        let (index, next) = modes
            .mode_list()
            .find(|(i, m)| *i != modes.current && Some(*m) != modes.current_mode())
            .ok_or("no alternate display mode")?;
        let verify = |i| {
            let (rc, current) = gpu::modes();
            require(rc == 0 && current.current == i, "mode index mismatch")?;
            let m = current.current_mode().ok_or("no current mode")?;
            let shown = shown_display(&screen_check()?)?;
            require(
                shown.display == (m.width as usize, m.height as usize),
                "stale screen extent",
            )?;
            check_screen(&tty)
        };
        let rc = gpu::set_mode(index);
        require(
            rc == 0,
            &format!("SET_MODE {}x{} returned {rc}", next.width, next.height),
        )?;
        let result = verify(index);
        require(gpu::set_mode(modes.current) == 0, "mode restore failed")?;
        verify(modes.current)?;
        result
    })
}

pub fn font_permission() -> CaseResult {
    measured(|| {
        Child::spawn(|| {
            libbreenix::process::setsid().map_err(|e| e.to_string())?;
            let tty = Term::vt(2)?;
            let (rc, modes) = gpu::modes();
            require(rc == 0, "MODES")?;
            // SAFETY: SETUID takes the numeric ID by value.
            require(unsafe { raw::syscall1(nr::SETUID, 1000) } == 0, "setuid")?;
            tty.fails("foreign reset", VT_FONTRESET, 0, EPERM)?;
            tty.fails("foreign font", PIO_FONTX, 0, EPERM)?;
            tty.fails("foreign Unicode map", PIO_UNIMAP, 0, EPERM)?;
            require(gpu::set_mode(modes.current) == -EPERM, "non-root SET_MODE")
        })?
        .finish(5000)
    })
}

pub fn ls_proc_fd() -> CaseResult {
    measured(|| {
        let output = Command::new("/bin/ls")
            .args(["-l", "-gG", "--time-style=+fixed", "/proc/self/fd"])
            .env("LC_ALL", "C.UTF-8")
            .output()
            .map_err(|e| e.to_string())?;
        let expected = include_str!("../../../userland/ls/suite/golden/proc-self-fd.out");
        let text = std::str::from_utf8(&output.stdout).map_err(|e| e.to_string())?;
        let mut rest = text;
        // Only the inode numbers and PID are variable in this golden.
        for (i, part) in expected.split("{time}").enumerate() {
            if i > 0 {
                let number = rest.bytes().take_while(u8::is_ascii_digit).count();
                require(number > 0, "missing pipe inode or PID")?;
                rest = &rest[number..];
            }
            rest = rest
                .strip_prefix(part)
                .ok_or_else(|| format!("proc-self-fd differs: {text}"))?;
        }
        require(
            rest.is_empty() && output.status.success() && output.stderr.is_empty(),
            "proc-self-fd status or trailing output",
        )
    })
}

pub fn stty_pty() -> CaseResult {
    measured(|| {
        use libbreenix::{pty, types::OwnedFd};
        use std::os::unix::fs::OpenOptionsExt;
        for (word, reason, flags) in [
            ("cs5", "unable to perform all requested operations", 0xbf),
            ("cs6", "Invalid argument", 0xbf),
            ("cs7", "Invalid argument", 0xbf),
            ("parenb", "Invalid argument", 0xbf),
            ("-cread", "Invalid argument", 0xbf),
            ("evenp", "Invalid argument", 0xbf),
            ("oddp", "unable to perform all requested operations", 0x2bf),
        ] {
            let (master, path) = pty::openpty().map_err(|e| e.to_string())?;
            let master = OwnedFd::new(master);
            let path =
                std::str::from_utf8(pty::slave_path_bytes(&path)).map_err(|e| e.to_string())?;
            let slave = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(pty::O_NOCTTY)
                .open(path)
                .map_err(|e| e.to_string())?;
            let mut state = libbreenix::termios::Termios::default();
            libbreenix::termios::tcgetattr(master.fd(), &mut state).map_err(|e| e.to_string())?;
            require(state.c_cflag == 0xbf, "PTY initial flags")?;
            let output = Command::new("/bin/stty")
                .arg(word)
                .stdin(slave)
                .env("LC_ALL", "C.UTF-8")
                .output()
                .map_err(|e| e.to_string())?;
            libbreenix::termios::tcgetattr(master.fd(), &mut state).map_err(|e| e.to_string())?;
            // bcapture --linux stty on the reference PTY, coreutils 9.7-3.
            require(
                output.status.code() == Some(1)
                    && output.stdout.is_empty()
                    && output.stderr == format!("stty: 'standard input': {reason}\n").as_bytes()
                    && state.c_cflag == flags,
                &format!("{word}: {output:?}, flags {:#x}", state.c_cflag),
            )?;
        }
        Ok(())
    })
}
