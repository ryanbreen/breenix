use crate::{host, scratch::Scratch, Operation};
use bu_case::{Case, MAX_OUTPUT};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd, OwnedFd},
    process::{Child, Command, ExitStatus},
    time::Instant,
};

struct Group(Child, bool);

#[cfg(all(test, target_os = "macos"))]
#[test]
fn zombie_group_cleanup() -> io::Result<()> {
    use std::{os::unix::process::CommandExt, process::Stdio};
    unsafe extern "C" {
        fn observe_exit(pid: i32) -> i32;
    }
    let mut group = Group(
        Command::new("/bin/cat")
            .process_group(0)
            .stdin(Stdio::piped())
            .spawn()?,
        false,
    );
    let mut member = Command::new("/usr/bin/true")
        .process_group(group.0.id() as i32)
        .spawn()?;
    // SAFETY: waitid observes our child without releasing its PID.
    assert_eq!(unsafe { observe_exit(member.id() as i32) }, 0);
    assert!(group.0.wait()?.success());
    let result = group.finish();
    assert!(member.wait()?.success());
    assert!(result?.success());
    Ok(())
}
// The last close of a PTY slave waits for its output, so an unread
// master holds the member in exit. kill(2) then returns EPERM for it.
#[cfg(all(test, target_os = "macos"))]
#[test]
fn exiting_group_cleanup() -> io::Result<()> {
    use std::{os::unix::process::CommandExt, process::Stdio};
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
        fn group_exited(pid: i32) -> i32;
    }
    let mut group = Group(
        Command::new("/bin/cat")
            .process_group(0)
            .stdin(Stdio::piped())
            .spawn()?,
        false,
    );
    let pgid = group.0.id() as i32;
    let (mut master, slave) = host::pair(true)?;
    // SAFETY: group_exited only queries the process table.
    let live = unsafe { group_exited(pgid) };
    let mut member = Command::new("/bin/sh")
        .args(["-c", "read go; printf held"])
        .process_group(pgid)
        .stdin(Stdio::piped())
        .stdout(slave)
        .spawn()?;
    assert!(group.0.wait()?.success());
    member.stdin.take().unwrap().write_all(b"\n")?;
    let deadline = Instant::now() + std::time::Duration::from_secs(10);
    // SAFETY: signal 0 only checks the private group, which the unreaped
    // member keeps allocated.
    while unsafe { kill(-pgid, 0) } == 0 {
        assert!(Instant::now() < deadline, "member did not exit");
        std::thread::yield_now();
    }
    let error = io::Error::last_os_error();
    let held = member.try_wait()?.is_none();
    let result = group.finish();
    let mut out = [0; 4];
    master.read_exact(&mut out)?;
    assert!(member.wait()?.success());
    // A live member still counts, and an empty group does not.
    // SAFETY: as above.
    assert_eq!((live, unsafe { group_exited(pgid) }), (0, 1));
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(held && &out == b"held");
    assert!(result?.success());
    Ok(())
}

impl Group {
    fn finish(&mut self) -> io::Result<ExitStatus> {
        let cleanup = host::kill_process_group(self.0.id()).op("kill process group");
        if cleanup.is_err()
            && self
                .0
                .try_wait()
                .op("check child during cleanup")?
                .is_none()
        {
            self.0.kill().op("kill child during cleanup")?;
        }
        let status = self.0.wait().op("reap case child")?;
        self.1 = true;
        cleanup.map(|_| status)
    }
}
impl Drop for Group {
    fn drop(&mut self) {
        if !self.1 {
            let _ = self.finish();
        }
    }
}

// POSIX poll(2): pollfd has int fd, short events, and short revents.
// Darwin, FreeBSD, and Linux poll(2) use POLLIN=1 and POLLOUT=4.
#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}
#[cfg(target_os = "linux")]
type Count = usize;
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
type Count = u32;
unsafe extern "C" {
    fn poll(fds: *mut PollFd, n: Count, timeout: i32) -> i32;
}

fn watch(file: &Option<File>, events: i16) -> PollFd {
    PollFd {
        fd: file.as_ref().map_or(-1, AsRawFd::as_raw_fd),
        events,
        revents: 0,
    }
}

fn drain(
    file: &mut Option<File>,
    bytes: &mut Vec<u8>,
    prefix: Option<usize>,
    pty: bool,
) -> io::Result<bool> {
    let mut buf = [0; 8192];
    let Some(reader) = file else { return Ok(true) };
    let limit = (prefix.unwrap_or(MAX_OUTPUT + 1) - bytes.len()).min(buf.len());
    match reader.read(&mut buf[..limit]) {
        Ok(0) => *file = None,
        Ok(n) => {
            bytes.extend_from_slice(&buf[..n]);
            if bytes.len() > MAX_OUTPUT {
                return Err(io::Error::other("captured output exceeds 1 MiB"));
            }
            if prefix == Some(bytes.len()) {
                *file = None;
            }
            return Ok(false);
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(true),
        // Linux PTY master reports EIO when the last slave closes.
        Err(e) if pty && e.raw_os_error() == Some(5) => *file = None,
        Err(e) => return Err(e),
    }
    Ok(true)
}

pub fn run(
    mut cmd: Command,
    #[cfg(any(target_os = "macos", target_os = "freebsd"))] terminal: Option<(File, File)>,
    case: &Case,
    (prefix, input): (Option<usize>, Option<&[u8]>),
    deadline: Instant,
    budget: &Scratch<'_>,
    mut tree: Option<&mut crate::process_fixture::Tree>,
) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut master = None;
    let mut pending = input.unwrap_or_default();
    let mut pipe: Option<File> = None;
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let mut playback = None;
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    if let (Some(script), Some(terminal)) = (&case.script, terminal) {
        if input.is_some() {
            let (reader, writer) = io::pipe().op("create input pipe")?;
            cmd.stdin(reader);
            if !pending.is_empty() {
                pipe = Some(File::from(OwnedFd::from(writer)));
            }
        }
        let (tty, state) = host::Playback::start(script, terminal, &mut cmd, input.is_some())
            .op("prepare PTY playback")?;
        master = Some(tty);
        playback = Some(state);
    }
    if case.env.contains_key("BTEST_TERMINAL") {
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let (tty, slave) = host::pair(true).op("open raw PTY")?;
        #[cfg(target_os = "linux")]
        let (tty, slave) = host::pair().op("open raw PTY")?;
        cmd.stdin(slave.try_clone().op("duplicate PTY slave")?)
            .stdout(slave);
        master = Some(tty);
    }
    let pty = master.is_some();
    let mut group = Group(cmd.spawn().op("spawn case")?, false);
    drop(cmd);
    // On early return, clean up the foreground job before its session leader.
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let mut playback = playback;
    let mut stdout = master.or_else(|| group.0.stdout.take().map(|v| File::from(OwnedFd::from(v))));
    let mut stderr = group.0.stderr.take().map(|v| File::from(OwnedFd::from(v)));
    for stream in [&stdout, &stderr, &pipe].into_iter().flatten() {
        host::nonblocking(stream.as_fd()).op("set nonblocking capture fd")?;
    }
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut status = None;
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "case or suite timed out",
            ));
        }
        if status.is_none() {
            budget.check().map_err(io::Error::other)?;
            let exited = group.0.try_wait().op("poll case child")?.is_some();
            #[cfg(any(target_os = "macos", target_os = "freebsd"))]
            if let Some(j) = playback.as_mut().and_then(|p| p.job.as_mut()) {
                j.started(group.0.id())?;
            }
            if exited {
                status = Some(group.finish()?);
            }
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let previous = out.len();
        let drained = drain(&mut stdout, &mut out, prefix, pty).op("read stdout")?;
        drain(&mut stderr, &mut err, None, false).op("read stderr")?;
        if let Some(workers) = tree.as_mut() {
            workers.observe(&out)?;
        }
        let done = status.is_some() && drained && stderr.is_none();
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if let Some(p) = &mut playback {
            if done {
                if let Some(job) = &mut p.job {
                    status = Some(job.status(status.unwrap(), &err)?);
                }
            }
            if let Some(record) = p.advance(
                &mut stdout,
                status.is_none().then(|| group.0.id()),
                &out[previous..],
                done,
            )? {
                return Ok((status.unwrap(), record, err));
            }
        }
        if done && stdout.is_none() && case.script.is_none() {
            return Ok((status.unwrap(), out, err));
        }
        if !pending.is_empty() {
            let writer = if case.script.is_some() {
                pipe.as_mut()
            } else {
                stdout.as_mut()
            };
            let writer = writer.ok_or_else(|| io::Error::other("terminal closed before input"))?;
            match writer.write(pending) {
                Ok(n) => pending = &pending[n..],
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                Err(e) if e.kind() == io::ErrorKind::BrokenPipe && pipe.is_some() => pending = &[],
                Err(e) => return Err(e).op("write case input"),
            }
            if pending.is_empty() {
                pipe = None;
            }
        }
        let events = if !pending.is_empty() && pipe.is_none() {
            1 | 4
        } else {
            1
        };
        let mut fds = [watch(&stdout, events), watch(&stderr, 1), watch(&pipe, 4)];
        // Also observe exits when a descendant keeps both pipes open.
        let ms = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(10);
        // SAFETY: the array is live and contains only borrowed descriptors.
        if unsafe { poll(fds.as_mut_ptr(), fds.len() as Count, ms as i32) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e).op("poll capture descriptors");
            }
        }
    }
}
