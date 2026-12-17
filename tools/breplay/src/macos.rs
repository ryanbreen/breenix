use bu_case::{Case, Script, Step, MAX_OUTPUT};
use libvt::TermEmu;
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Write},
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::{Command, Stdio},
};

#[path = "../../../userland/btest/src/screen.rs"]
mod display;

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
pub fn unprivileged() -> io::Result<()> {
    // SAFETY: no arguments.
    let (uid, euid) = unsafe { (native::getuid(), native::geteuid()) };
    if uid == 0 || euid != uid {
        return Err(io::Error::other("requires an unprivileged account"));
    }
    Ok(())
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
    check(unsafe { native::terminate_group(pid as i32) })
}

// sandbox-exec(1): parameter substitution keeps paths out of profile syntax.
pub fn command(binary: &Path, dir: &Path, case: &Case, program: &str) -> io::Result<Command> {
    let mut cmd = Command::new("/usr/bin/sandbox-exec");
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
    if crate::recorder_shell(program, case) {
        // Only new PTY device names can be opened for writing. Protect
        // terminals already in use, including the invoking session.
        profile.push_str(
            r##"
            (allow file-write-data (literal "/dev/ptmx") (regex #"^/dev/ttys[0-9][0-9][0-9]+$"))
        "##,
        );
        for entry in std::fs::read_dir("/dev")? {
            let name = entry?.file_name();
            if let Some(index) = name.to_str().and_then(|n| n.strip_prefix("ttys")) {
                if index.len() >= 3 && index.bytes().all(|b| b.is_ascii_digit()) {
                    profile.push_str(&format!(
                        "(deny file-write-data (literal \"/dev/ttys{index}\"))\n"
                    ));
                }
            }
        }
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
    check(limit)?;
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

fn closed(script: &Script) -> bool {
    matches!(
        script.steps.last(),
        Some(Step::Exit {
            stdout_closed: true,
            ..
        })
    )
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

pub struct Playback<'a> {
    control: File,
    vt: TermEmu,
    script: &'a Script,
    index: usize,
    launch: usize,
    record: Vec<u8>,
}
impl<'a> Playback<'a> {
    pub fn start(script: &'a Script, cmd: &mut Command, piped: bool) -> io::Result<(File, Self)> {
        let (master, slave) = pair(false)?;
        if !piped {
            cmd.stdin(slave.try_clone()?);
        }
        if closed(script) {
            if piped || script.steps.len() != 1 {
                return Err(io::Error::other("invalid closed PTY stdout"));
            }
            cmd.stdout(Stdio::from(io::pipe()?.0));
        } else {
            cmd.stdout(slave.try_clone()?);
        }
        let mut p = Self {
            control: master.try_clone()?,
            vt: TermEmu::new_wide(80, 24),
            script,
            index: 0,
            launch: 0,
            record: Vec::new(),
        };
        while let Step::Resize { rows, cols } = script.steps[p.index] {
            p.resize(rows, cols)?;
            p.index += 1;
        }
        p.launch = p.index;
        p.settings("before")?;
        Ok((master, p))
    }
    fn resize(&mut self, rows: u16, cols: u16) -> io::Result<()> {
        // SAFETY: a master copy is held for the final settings check.
        check(unsafe { native::resize_pty(self.control.as_raw_fd(), rows, cols) })?;
        self.vt.resize(cols.into(), rows.into());
        Ok(())
    }
    fn settings(&mut self, phase: &str) -> io::Result<()> {
        let values = read_settings(&self.control)
            .map_err(|e| io::Error::new(e.kind(), format!("{phase} settings: {e}")))?;
        write!(
            self.record,
            "{phase} {}x{} {:x}",
            values[0], values[1], values[2]
        )?;
        for x in &values[3..] {
            write!(self.record, ":{x:x}")?;
        }
        writeln!(self.record)
    }
    pub fn advance(
        &mut self,
        master: &mut Option<File>,
        pid: Option<u32>,
        bytes: &[u8],
        done: bool,
    ) -> io::Result<Option<Vec<u8>>> {
        self.vt.feed(bytes);
        if done {
            self.vt.finish_utf8();
        }
        loop {
            if self.record.len() > MAX_OUTPUT {
                return Err(io::Error::other("terminal capture exceeds 1 MiB"));
            }
            if !self.vt.replies.is_empty() {
                if done {
                    return Err(io::Error::other("terminal closed before input"));
                }
                let tty = master
                    .as_mut()
                    .ok_or_else(|| io::Error::other("terminal closed before input"))?;
                match tty.write(self.vt.replies.make_contiguous()) {
                    Ok(n) => {
                        self.vt.replies.drain(..n);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                    Err(e) => return Err(e),
                }
                if !self.vt.replies.is_empty() {
                    return Ok(None);
                }
            }
            let step = &self.script.steps[self.index];
            match step {
                Step::Wait { .. } if display::wait_matches(&self.vt, step) => {
                    self.settings("during")?
                }
                Step::Wait { .. } if done => return Err(io::Error::other("missed terminal wait")),
                Step::Wait { .. } => return Ok(None),
                Step::Screen { colors } => self
                    .record
                    .extend(display::screen(&self.vt, *colors).as_bytes()),
                Step::Send(keys) => self.vt.replies.extend(keys),
                Step::Resize { rows, cols } => self.resize(*rows, *cols)?,
                Step::Signal(_) if pid.is_none() => {
                    return Err(io::Error::other("child exited before signal"))
                }
                Step::Signal(_) if self.index == self.launch && bytes.is_empty() => {
                    return Ok(None)
                }
                Step::Signal(n) => {
                    // SAFETY: unreaped child of this case.
                    check(unsafe { native::kill(pid.unwrap() as i32, *n) })?;
                }
                Step::Stopped => return Err(io::Error::other("foreground job fixture")),
                Step::Exit { terminal_only, .. } if done => {
                    self.settings("after")?;
                    if !terminal_only {
                        self.record
                            .extend(display::screen(&self.vt, false).as_bytes());
                    }
                    if self.record.len() > MAX_OUTPUT {
                        return Err(io::Error::other("screen too large"));
                    }
                    return Ok(Some(std::mem::take(&mut self.record)));
                }
                Step::Exit { .. } => return Ok(None),
            }
            self.index += 1;
        }
    }
}
