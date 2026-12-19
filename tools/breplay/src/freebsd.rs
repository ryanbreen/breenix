//! Dedicated FreeBSD guest. Keep case limits below inherited limits.
use bu_case::Case;
pub use bu_sys::{kill_process_group, nonblocking};
use bu_sys::{launch, process, terminal::*};
use std::{
    fs::File,
    io,
    os::{fd::AsFd, unix::process::CommandExt},
    path::Path,
    process::Command,
};

#[path = "playback.rs"]
mod playback;
pub use playback::Playback;

#[test]
fn replay_native_settings() -> io::Result<()> {
    let (master, slave) = pair(false)?;
    assert_eq!(
        &read_settings(&master)?[..6],
        &[24, 80, 0x500, 5, 0xbf, 0x8a3b]
    );
    assert!(Command::new("/bin/stty")
        .args(["-echo", "cs7", "9600", "-tabs", "rows", "33"])
        .stdin(slave.try_clone()?)
        .status()?
        .success());
    assert_eq!(
        &read_settings(&master)?[..6],
        &[33, 80, 0x500, 0x1805, 0xad, 0x8a33]
    );
    drop(slave);
    assert_eq!(read_settings(&master)?[0], 33);
    Ok(())
}

#[test]
fn zero_speed() -> io::Result<()> {
    let (master, slave) = pair(false)?;
    let mut t = bu_sys::terminal_attributes(slave.as_fd())?;
    t.c_ispeed = 0;
    t.c_ospeed = 0;
    bu_sys::set_terminal_attributes(slave.as_fd(), TCSADRAIN, &t)?;
    let actual = bu_sys::terminal_attributes(master.as_fd())?;
    // FreeBSD 15.2 stty 0 followed by stty -g reports both rates as 50.
    assert_eq!((actual.c_ispeed, actual.c_ospeed), (50, 50));
    assert_eq!(read_settings(&master)?[4], 0xb1);
    Ok(())
}

#[test]
fn child_limits() -> io::Result<()> {
    let mut cmd = Command::new("/bin/sh");
    limits(&mut cmd, 64 << 20);
    let out = cmd
        .args(["-c", "ulimit -t && ulimit -f && ulimit -u && ulimit -v"])
        .output()?;
    assert!(out.status.success(), "{out:?}");
    assert_eq!(out.stdout, b"2\n32768\n256\n65536\n");
    Ok(())
}

#[cfg(cross_freebsd)]
pub fn verify(program: &str, path: &Path) -> io::Result<()> {
    use std::fmt::Write;
    let mut hash = bu_hash::new("sha256", None).unwrap();
    hash.update(&std::fs::read(path)?);
    let mut record = String::new();
    for byte in hash.finish() {
        write!(record, "{byte:02x}").unwrap();
    }
    write!(record, " {program}").unwrap();
    if !include_str!(concat!(env!("OUT_DIR"), "/checked"))
        .lines()
        .any(|line| line == record)
    {
        return Err(io::Error::other(
            "executable does not match checked FreeBSD artifact",
        ));
    }
    Ok(())
}

pub fn priority() -> io::Result<(i32, i32)> {
    Ok((process::getpriority(process::Scope::Process, 0)?, 20))
}
/// The guest account exists for replay. Confirm with ps(1) that its processes
/// are this one and the login session that started it.
pub fn private_account() -> io::Result<bool> {
    let ps = Command::new("/bin/ps")
        .args([
            "-ax", "-o", "pid=", "-o", "ppid=", "-o", "uid=", "-o", "ruid=",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()?;
    let probe = ps.id();
    let out = ps.wait_with_output()?;
    if !out.status.success() {
        return Err(io::Error::other("ps failed"));
    }
    let table = String::from_utf8(out.stdout).map_err(io::Error::other)?;
    sole(&table, bu_sys::user_ids().0, std::process::id(), probe)
}

fn sole(table: &str, account: u32, runner: u32, probe: u32) -> io::Result<bool> {
    let mut rows = std::collections::BTreeMap::new();
    for line in table.lines() {
        let row: Vec<u32> = line
            .split_ascii_whitespace()
            .map(|word| word.parse().map_err(io::Error::other))
            .collect::<io::Result<_>>()?;
        let [pid, parent, uid, ruid] = row.as_slice() else {
            return Err(io::Error::other(
                "expected PID, PPID, UID, and RUID from ps",
            ));
        };
        rows.insert(*pid, (*parent, *uid == account || *ruid == account));
    }
    if !rows.contains_key(&runner) {
        return Err(io::Error::other("ps omitted the runner"));
    }
    // Remove each ancestor as it is visited, so a cycle ends the walk.
    let mut next = Some(runner);
    while let Some((parent, _)) = next.and_then(|pid| rows.remove(&pid)) {
        next = Some(parent);
    }
    rows.remove(&probe);
    Ok(!rows.values().any(|(_, ours)| *ours))
}

#[test]
fn priority_requires_four_columns() {
    let login = "62 1 1001 1001\n63 62 1001 1001\n";
    for row in ["70 1", "70 1 1002", "70 1 1002 1002 0"] {
        assert!(
            sole(&format!("{login}{row}\n"), 1001, 62, 63).is_err(),
            "{row}"
        );
    }
}

#[test]
fn account_is_private() -> io::Result<()> {
    // sshd, its session for the account, the shell, the runner, and ps.
    let login =
        "1 0 0 0\n50 1 0 0\n60 50 1001 1001\n61 60 1001 1001\n62 61 1001 1001\n63 62 1001 1001\n";
    assert!(sole(login, 1001, 62, 63)?);
    // A second login, a sibling job, and a set-user-ID process count.
    for other in [
        "70 50 1001 1001\n",
        "71 61 1001 1001\n",
        "72 1 0 1001\n",
        "73 1 1001 0\n",
    ] {
        assert!(!sole(&format!("{login}{other}"), 1001, 62, 63)?, "{other}");
    }
    assert!(sole(&format!("{login}80 1 1002 1002\n"), 1001, 62, 63)?);
    assert!(sole("1 0 0 0\n", 1001, 62, 63).is_err());
    // A child of this test belongs to the account, so the live query sees it.
    let mut child = Command::new("/bin/cat")
        .stdin(std::process::Stdio::piped())
        .spawn()?;
    let private = private_account();
    drop(child.stdin.take());
    child.wait()?;
    assert!(!private?);
    Ok(())
}

pub fn contained_root() -> io::Result<bool> {
    account(bu_sys::user_ids(), jailed)
}

// FreeBSD jail(8), Sysctl MIB Entries. Ask the base system directly, with
// neither a PATH lookup nor inherited sysctl(8) formatting options.
fn jailed() -> io::Result<bool> {
    let out = Command::new("/sbin/sysctl")
        .env_clear()
        .args(["-n", "security.jail.jailed"])
        .output()?;
    Ok(out.status.success() && out.stdout == b"1\n")
}

fn account((uid, euid): (u32, u32), jailed: impl FnOnce() -> io::Result<bool>) -> io::Result<bool> {
    if (uid, euid) == (0, 0) && jailed()? {
        return Ok(true);
    }
    if uid == 0 || uid != euid {
        return Err(io::Error::other("requires an unprivileged account"));
    }
    Ok(false)
}

#[test]
fn root_gate_jail() -> io::Result<()> {
    assert!(!account((1001, 1001), || panic!())?);
    for ids in [(1001, 0), (0, 1001)] {
        assert!(account(ids, || Ok(true)).is_err());
    }
    // Run unprivileged outside the jail, like the private-account probe.
    assert!(!jailed()?);
    assert!(account((0, 0), jailed).is_err());
    assert!(account((0, 0), || Err(io::Error::other("no sysctl"))).is_err());
    assert!(account((0, 0), || Ok(true))?);
    Ok(())
}
pub fn invalid_name(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::InvalidFilename
}

pub fn command(
    binary: &Path,
    _dir: &Path,
    case: &Case,
    program: &str,
    _slave: Option<&File>,
) -> io::Result<Command> {
    if crate::shell(program, case) && !Path::new("/bin/sh").is_file() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let mut cmd = crate::job::command(binary, case)?;
    launch::new_session(&mut cmd, false);
    if case.script.as_ref().is_some_and(|s| !playback::closed(s)) {
        launch::controlling_stdout(&mut cmd);
    }
    limits(&mut cmd, case.fuzz.as_ref().map_or(64 << 20, |f| f.memory));
    Ok(cmd)
}

// FreeBSD getrlimit(2), setrlimit(2), and sh(1). child_limits reads
// CPU seconds, file blocks, process count, and virtual KiB in the child.
fn limits(cmd: &mut Command, memory: u64) {
    unsafe extern "C" {
        fn getrlimit(which: i32, pair: *mut [i64; 2]) -> i32;
        fn setrlimit(which: i32, pair: *const [i64; 2]) -> i32;
    }
    // SAFETY: scalar operations and two live rlim_t fields between fork and exec.
    unsafe {
        cmd.pre_exec(move || {
            for (which, cap) in [
                (0, 2),
                (1, 16 << 20),
                (7, 256),
                (10, memory.min(i64::MAX as u64) as i64),
            ] {
                let mut pair = [0; 2];
                if getrlimit(which, &mut pair) < 0
                    || setrlimit(which, &pair.map(|x| x.min(cap))) < 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

fn signal(pid: i32, n: i32) -> io::Result<()> {
    process::kill(pid, n)
}
fn resize(master: &File, rows: u16, cols: u16) -> io::Result<()> {
    set_window_size(
        master.as_fd(),
        &Winsize {
            ws_row: rows,
            ws_col: cols,
            ..Default::default()
        },
    )
}

// btest terminal wire order. FreeBSD has no VSWTC.
use cc::*;
const SLOTS: [usize; 17] = [
    VINTR, VQUIT, VERASE, VKILL, VEOF, VTIME, VMIN, NCCS, VSTART, VSTOP, VSUSP, VEOL, VREPRINT,
    VDISCARD, VWERASE, VLNEXT, VEOL2,
];
pub fn pair(raw: bool) -> io::Result<(File, File)> {
    let (master, slave) = process::terminal_pair()?;
    let mut attrs = Termios {
        c_iflag: iflag::ICRNL | iflag::IXON,
        c_oflag: oflag::OPOST | oflag::ONLCR,
        c_cflag: mask(CONTROL, "cs") | mask(CONTROL, "cread"),
        c_lflag: lflag::ISIG
            | lflag::ICANON
            | lflag::ECHO
            | lflag::ECHOE
            | lflag::ECHOK
            | lflag::IEXTEN
            | mask(LOCAL, "echoctl")
            | mask(LOCAL, "echoke"),
        c_ispeed: 38400,
        c_ospeed: 38400,
        ..Default::default()
    };
    attrs.c_cc[..NATIVE_NCCS].fill(DISABLED);
    for (slot, value) in SLOTS.into_iter().zip([
        3, 28, 127, 21, 4, 0, 1, 0, 17, 19, 26, DISABLED, 18, 15, 23, 22, DISABLED,
    ]) {
        if slot != NCCS {
            attrs.c_cc[slot] = value;
        }
    }
    if raw {
        cfmakeraw(&mut attrs)?;
    }
    bu_sys::set_terminal_attributes(slave.as_fd(), TCSANOW, &attrs)?;
    resize(&master, 24, 80)?;
    Ok((master, slave))
}

fn mask(group: &[(&str, u32)], name: &str) -> u32 {
    group.iter().find(|(key, _)| *key == name).unwrap().1
}
fn translate(mut bits: u32, group: &[(&str, u32)], wire: &[(&str, u32)]) -> io::Result<u32> {
    let mut out = 0;
    for &(key, value) in wire {
        let flag = mask(group, key);
        if bits & flag != 0 {
            out |= value;
            bits &= !flag;
        }
    }
    if bits != 0 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(out)
}
fn read_settings(master: &File) -> io::Result<[u32; 26]> {
    let w = window_size(master.as_fd())?;
    let t = bu_sys::terminal_attributes(master.as_fd())?;
    let mut v = [0; 26];
    v[0] = w.ws_row.into();
    v[1] = w.ws_col.into();
    v[2] = translate(
        t.c_iflag,
        INPUT,
        &[
            ("ignbrk", 1),
            ("brkint", 2),
            ("ignpar", 4),
            ("parmrk", 8),
            ("inpck", 16),
            ("istrip", 32),
            ("inlcr", 64),
            ("igncr", 128),
            ("icrnl", 256),
            ("ixon", 1024),
            ("ixany", 2048),
            ("ixoff", 4096),
            ("imaxbel", 8192),
            ("iutf8", 16384),
        ],
    )?;
    v[3] = translate(
        t.c_oflag,
        OUTPUT,
        &[
            ("opost", 1),
            ("onlcr", 4),
            ("ocrnl", 8),
            ("onocr", 16),
            ("onlret", 32),
            ("tab", 0x1800),
        ],
    )?;
    let cs = mask(CONTROL, "cs");
    let speed = match (t.c_ispeed, t.c_ospeed) {
        (0, 0) => 0,
        (50, 50) => 1,
        (9600, 9600) => 13,
        (38400, 38400) => 15,
        _ => return Err(io::ErrorKind::Unsupported.into()),
    };
    v[4] = speed
        | ((t.c_cflag & cs) >> cs.trailing_zeros() << 4)
        | translate(
            t.c_cflag & !cs,
            CONTROL,
            &[
                ("cread", 128),
                ("cstopb", 64),
                ("parenb", 256),
                ("parodd", 512),
                ("hupcl", 1024),
                ("clocal", 2048),
            ],
        )?;
    v[5] = translate(
        t.c_lflag,
        LOCAL,
        &[
            ("isig", 1),
            ("icanon", 2),
            ("echo", 8),
            ("echoe", 16),
            ("echok", 32),
            ("echonl", 64),
            ("noflsh", 128),
            ("tostop", 256),
            ("echoctl", 512),
            ("echoprt", 1024),
            ("echoke", 2048),
            ("iexten", 32768),
        ],
    )?;
    for (i, slot) in SLOTS.into_iter().enumerate() {
        if slot != NCCS {
            let c = t.c_cc[slot];
            if c != DISABLED || matches!(slot, VTIME | VMIN) {
                v[i + 7] = c.into();
            }
        }
    }
    Ok(v)
}
