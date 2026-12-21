use crate::Operation;
use bu_case::Case;
use std::{
    ffi::OsString,
    fs::File,
    io,
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::Command,
};

#[path = "playback.rs"]
mod playback;
use playback::closed;
pub use playback::Playback;

fn signal(pid: i32, n: i32) -> io::Result<()> {
    // SAFETY: unreaped child of this case.
    check(unsafe { native::kill(pid, n) })
}
fn resize(master: &File, rows: u16, cols: u16) -> io::Result<()> {
    // SAFETY: the descriptor stays live throughout the call.
    check(unsafe { native::resize_pty(master.as_raw_fd(), rows, cols) })
}

mod native {
    // POSIX getuid(2), geteuid(2), and kill(2). The remaining calls
    // pass scalars or output buffers to this crate's native.c.
    unsafe extern "C" {
        pub fn getuid() -> u32;
        pub fn geteuid() -> u32;
        pub fn kill(pid: i32, signal: i32) -> i32;
        pub fn process_limit() -> i32;
        pub fn prepare_child(controlling: i32, limit: i32, memory: u64) -> i32;
        pub fn invalid_name(error: i32) -> i32;
        pub fn inherited_priority(value: *mut i32) -> i32;
        pub fn make_nonblocking(fd: i32) -> i32;
        pub fn terminate_group(pid: i32) -> i32;
        pub fn terminal_pair(master: *mut i32, slave: *mut i32, raw: i32) -> i32;
        pub fn resize_pty(fd: i32, rows: u16, cols: u16) -> i32;
        pub fn settings(fd: i32, values: *mut u32) -> i32;
    }
}

fn check(result: i32) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
pub fn priority() -> io::Result<(i32, i32)> {
    let mut value = 0;
    // SAFETY: the output slot remains live for the call.
    check(unsafe { native::inherited_priority(&mut value) })?;
    // macOS getpriority(2), priority_from_the_launcher. On macOS 27.0.1
    // setpriority(PRIO_PROCESS, 0, 25) read back as 20.
    Ok((value, 20))
}
/// The account is a person's, so a suite must not change its other processes.
pub fn private_account() -> io::Result<bool> {
    Ok(false)
}
pub fn contained_root() -> io::Result<bool> {
    // SAFETY: no arguments.
    let (uid, euid) = unsafe { (native::getuid(), native::geteuid()) };
    if uid == 0 || euid != uid {
        return Err(io::Error::other("requires an unprivileged account"));
    }
    Ok(false)
}
pub fn invalid_name(e: &io::Error) -> bool {
    // SAFETY: scalar errno.
    e.raw_os_error()
        .is_some_and(|n| unsafe { native::invalid_name(n) != 0 })
}
pub fn nonblocking(fd: BorrowedFd<'_>) -> io::Result<()> {
    // SAFETY: fd remains borrowed throughout.
    check(unsafe { native::make_nonblocking(fd.as_raw_fd()) })
}
pub fn kill_process_group(pid: u32) -> io::Result<()> {
    // SAFETY: setsid created this group in prepare_child.
    if pid <= 1 {
        return Err(io::Error::other("invalid group"));
    }
    let result = unsafe { native::terminate_group(pid as i32) };
    if result == -2 {
        return Err(io::Error::last_os_error()).op("sysctl(KERN_PROC_PGRP) after kill EPERM");
    }
    check(result)
}

// sandbox-exec(1): parameter substitution keeps paths out of profile syntax.
pub fn command(
    binary: &Path,
    dir: &Path,
    case: &Case,
    program: &str,
    slave: Option<&File>,
) -> io::Result<Command> {
    let mut cmd = crate::job::command(Path::new("/usr/bin/sandbox-exec"), case)?;
    let mut root = OsString::from("CASE=");
    root.push(dir);
    let mut exe = OsString::from("BIN=");
    exe.push(binary.parent().unwrap());
    let mut profile = String::from(
        r#"
        (version 1)
        (allow default)
        (deny network*)
        (deny file-write*)
        (allow file-write* (subpath (param "CASE")))
        (allow file-write-data (literal "/dev/null") (literal "/dev/tty"))
        (deny file-read-data)
        (allow file-read-data (subpath (param "CASE")) (subpath (param "BIN"))
            (subpath "/System") (subpath "/usr/lib") (subpath "/dev")
            (subpath "/private/var/db") (subpath "/private/preboot")
            (subpath "/Library/Apple") (subpath "/private/var/run") (literal "/"))
    "#,
    );
    if crate::shell(program, case) {
        profile.push_str(r#"(allow file-read-data (literal "/bin/sh"))"#);
    }
    if matches!(program, "ping" | "traceroute") && case.env.contains_key("LOOPBACK_PEER") {
        profile.push_str(r#"(allow network-outbound (remote ip "localhost:*"))
            (allow network-inbound (local ip "localhost:*"))"#);
        if program == "traceroute" && case.id == "udp" {
            profile.push_str(r#"(allow network-bind (local udp "*:*"))"#);
        }
    }
    if program == "syslogd" && case.id == "inet" {
        // -r binds a loopback UDP port, and --input sends each line to it.
        profile.push_str(
            r#"(allow network-bind (local udp "*:*"))
            (allow network-inbound (local udp "localhost:*"))
            (allow network-outbound (remote udp "localhost:*"))"#,
        );
    }
    if let Some(port) = crate::peer::port(program, &case.id) {
        // The sandbox accepts only its reserved loopback selector or a wildcard.
        profile.push_str(&format!(
            "(allow network-outbound (remote ip \"localhost:{port}\"))"
        ));
        if program == "nc" && case.id == "stream" {
            profile.push_str("(allow network-bind (local tcp \"*:49362\"))");
        }
        if matches!(
            program,
            "tftp" | "nc" | "dig" | "nslookup" | "host" | "ntpd"
        ) {
            profile.push_str("(allow network-bind (local udp \"*:*\") )");
        }
        if program == "ntpd" {
            // Replies reach a socket that is not connected.
            profile.push_str("(allow network-inbound (local udp \"localhost:*\"))");
        }
        if program == "tftp" {
            // The server selects its transfer port after receiving the request.
            profile.push_str("(allow network-inbound (local udp \"localhost:*\"))");
            profile.push_str("(allow network-outbound (remote udp \"localhost:*\"))");
        }
        if program == "ftp" && case.id == "files" {
            for data in 49369..=49374 {
                profile.push_str(&format!(
                    "(allow network-outbound (remote tcp \"localhost:{data}\"))"
                ));
            }
        }
        if program == "wget" && case.id == "binary" {
            profile.push_str(r#"(allow network-outbound (remote tcp "localhost:49408"))"#);
        }
        if program == "wget" && case.id == "cve-2021-31879-redirect-login" {
            // The redirect names localhost, so the second host differs.
            profile.push_str(r#"(allow file-read-data (literal "/private/etc/hosts"))"#);
        }
    }
    if program == "inetd" && case.id == "dispatch" {
        profile.push_str(r#"(allow network-bind network-inbound (local tcp "localhost:*"))"#);
    }
    if program == "nc" && case.id == "listen" {
        profile.push_str(r#"(allow network-bind network-inbound (local tcp "localhost:49388"))"#);
    }
    if program == "getent" && case.id == "loopback" {
        // The files service reads the address's first host line.
        profile.push_str(r#"(allow file-read-data (literal "/private/etc/hosts"))"#);
    }
    if program == "tftpd" && matches!(case.id.as_str(), "download" | "upload") {
        profile.push_str(r#"(allow network-bind network-inbound (local udp "localhost:*"))"#);
        profile.push_str(r#"(allow network-outbound (remote udp "localhost:*"))"#);
    }
    if program == "syslogd" && matches!(case.id.as_str(), "route" | "inet") {
        // The fixture sends to its own pathname inside the case directory.
        profile.push_str(r#"(allow network-bind network-outbound (subpath (param "CASE")))"#);
    }
    if matches!(program, "newgrp" | "sg") {
        // The group is looked up in the group file before any privilege check.
        profile.push_str(r#"(allow file-read-data (literal "/private/etc/group"))"#);
    }
    if matches!(program, "hostname" | "dnsdomainname") {
        // getaddrinfo(3) asks the system resolver, mDNSResponder(8).
        profile.push_str(
            r#"(allow file-read-data (literal "/private/etc/hosts"))
            (allow network-outbound (literal "/private/var/run/mDNSResponder"))"#,
        );
    }
    if crate::recorder_shell(program, case) {
        // Opening /dev/ptmx gives the process an extension for its own slave.
        // Other terminals stay protected, including the invoking session.
        // recorder_terminals is the recorded probe for both halves.
        profile.push_str(
            r##"
            (allow file-write-data (literal "/dev/ptmx")
                (require-all (regex #"^/dev/ttys[0-9]+$") (extension "com.apple.sandbox.pty")))
        "##,
        );
    }
    if let ("mesg", Some(slave)) = (program, slave) {
        // mesg(1) changes the mode of its own terminal. Only the slave opened
        // for this case is named, so other terminals keep their modes.
        // mesg_terminal is the recorded probe for both halves.
        let mut tty = OsString::from("TTY=");
        tty.push(
            bu_sys::identity::session::terminal_name(slave.as_raw_fd())
                .ok_or_else(|| io::Error::other("the PTY slave has no name"))?,
        );
        cmd.arg("-D").arg(tty);
        profile
            .push_str(r#"(allow file-write-mode (literal (string-append "/dev/" (param "TTY"))))"#);
    }
    cmd.arg("-D")
        .arg(root)
        .arg("-D")
        .arg(exe)
        .arg("-p")
        .arg(profile)
        .arg(binary);
    // SAFETY: no arguments. This runs in the parent before fork.
    let limit = unsafe { native::process_limit() };
    check(limit).op("sysctl(KERN_PROC_UID) for process limit")?;
    let memory = case.fuzz.as_ref().map_or(64 << 20, |f| f.memory);
    let controlling = case.script.as_ref().is_some_and(|s| !closed(s));
    // SAFETY: only session setup, resource limits, and an optional tty ioctl.
    unsafe {
        cmd.pre_exec(move || check(native::prepare_child(controlling.into(), limit, memory)));
    }
    Ok(cmd)
}

pub fn pair(raw: bool) -> io::Result<(File, File)> {
    let (mut master, mut slave) = (-1, -1);
    // SAFETY: both descriptor slots are live and transfer ownership on success.
    unsafe {
        check(native::terminal_pair(&mut master, &mut slave, raw.into()))?;
        Ok((File::from_raw_fd(master), File::from_raw_fd(slave)))
    }
}

fn read_settings(master: &File) -> io::Result<[u32; 26]> {
    let mut values = [0; 26];
    // SAFETY: native.c populates geometry, flags, and control slots 7..24.
    let rc = unsafe { native::settings(master.as_raw_fd(), values.as_mut_ptr()) };
    if rc == -2 {
        // std leaves Darwin ENOTSUP uncategorized. Preserve the native cause.
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            io::Error::last_os_error(),
        ));
    }
    check(rc)?;
    Ok(values)
}

// Another suite can free a terminal between the preparation of a recorder
// case and its openpty(3), which then receives the same device name. The
// recorder may use that terminal, but not one it did not allocate.
#[test]
fn recorder_terminals() -> io::Result<()> {
    use std::os::unix::ffi::OsStringExt;
    let suite = bu_case::Suite::parse(
        r#"{"format":1,"program":"script","binary":"script","cases":[{"id":"terminal","source":"manual","argv":[],"env":{"SHELL":"/bin/sh"}}]}"#,
    )
    .unwrap();
    let dir = std::env::temp_dir()
        .canonicalize()?
        .join(format!("breplay-terminal-{}", std::process::id()));
    std::fs::create_dir(&dir)?;
    let run = |program: &str, args: &[OsString], freed: Vec<(File, File)>| {
        let mut cmd = command(Path::new(program), &dir, &suite.cases[0], "script", None)?;
        drop(freed);
        cmd.args(args).stdin(std::process::Stdio::null()).output()
    };
    // Another process can take a freed name first, so free several.
    let held = (0..8).map(|_| pair(true)).collect::<io::Result<_>>()?;
    let reused = run(
        "/usr/bin/script",
        &["-q", "/dev/null", "/bin/echo", "over"].map(OsString::from),
        held,
    )?;
    let (_master, slave) = pair(true)?;
    let name = Command::new("/usr/bin/tty").stdin(slave).output()?.stdout;
    let name = OsString::from_vec(name.trim_ascii_end().to_vec());
    let mut write = OsString::from("printf over > ");
    write.push(&name);
    let foreign = run("/bin/sh", &["-c".into(), write], Vec::new())?;
    std::fs::remove_dir(dir)?;
    assert!(
        reused.status.success() && reused.stdout.ends_with(b"over\r\n"),
        "{reused:?}"
    );
    assert!(name.to_str().is_some_and(|n| n.starts_with("/dev/ttys")));
    assert!(!foreign.status.success(), "{foreign:?}");
    assert!(
        foreign.stderr.ends_with(b"Operation not permitted\n"),
        "{foreign:?}"
    );
    Ok(())
}

#[test]
fn mesg_terminal() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let suite = bu_case::Suite::parse(
        r#"{"format":1,"program":"mesg","binary":"mesg","cases":[{"id":"tty","source":"manual","argv":[],"steps":[{"exit":true}]}]}"#,
    )
    .unwrap();
    let dir = std::env::temp_dir().canonicalize()?;
    // Run chmod on a terminal with the profile for the first of two. macOS
    // revokes the first when its session ends, so open new ones each time.
    let chmod = |program: &str, own: bool| {
        let pairs = [pair(false)?, pair(false)?];
        let slave = &pairs[0].1;
        let target = &pairs[usize::from(!own)].1;
        let name = bu_sys::identity::session::terminal_name(target.as_raw_fd()).unwrap();
        let path = Path::new("/dev").join(name);
        let mode = || Ok::<_, io::Error>(std::fs::metadata(&path)?.permissions().mode());
        let before = mode()?;
        let chmod = Path::new("/bin/chmod");
        command(chmod, &dir, &suite.cases[0], program, Some(slave))?
            .arg("o+r")
            .arg(&path)
            .stdin(slave.try_clone()?)
            .stdout(slave.try_clone()?)
            .stderr(std::process::Stdio::null())
            .status()?;
        Ok::<_, io::Error>(before != mode()?)
    };
    assert!(chmod("mesg", true)?);
    assert!(!chmod("mesg", false)?);
    assert!(!chmod("other", true)?);
    Ok(())
}

#[test]
fn replay_native_settings() {
    // macOS stty(1) on private PTYs, read from the master as in Playback.
    for (args, output, control) in [
        ("-tabs", 0x1805, 0xbf),
        ("tabs", 5, 0xbf),
        ("cr1 tab1", 0xa05, 0xbf),
        ("cr2 tab2", 0x1405, 0xbf),
        ("cr3 -tabs", 0x1e05, 0xbf),
        ("cs5", 5, 0x8f),
        ("cs6", 5, 0x9f),
        ("cs7", 5, 0xaf),
        ("evenp", 5, 0x1af),
        ("oddp", 5, 0x3af),
        ("parenb", 5, 0x1bf),
        ("-cread", 5, 0x3f),
        ("9600", 5, 0xbd),
        ("0", 5, 0xb0),
        ("altwerase", 0, 0),
    ] {
        let (master, slave) = pair(false).unwrap();
        let status = Command::new("/bin/stty")
            .args(args.split_ascii_whitespace())
            .stdin(slave.try_clone().unwrap())
            .status()
            .unwrap();
        assert!(status.success(), "{args}");
        let result = read_settings(&master);
        if args == "altwerase" {
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Unsupported);
        } else {
            let values = result.unwrap_or_else(|e| panic!("{args}: {e}"));
            assert_eq!(&values[3..5], &[output, control], "{args}");
        }
    }
}
