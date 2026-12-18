use crate::{host, scratch::Scratch};
use bu_case::{Case, Stdout, MAX_OUTPUT};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd, OwnedFd},
    process::{Child, Command, ExitStatus},
    time::Instant,
};

struct Group(Child, bool);
impl Group {
    fn finish(&mut self) -> io::Result<ExitStatus> {
        let cleanup = host::kill_process_group(self.0.id());
        if cleanup.is_err() && self.0.try_wait()?.is_none() {
            self.0.kill()?;
        }
        let status = self.0.wait()?;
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
    case: &Case,
    input: Option<&[u8]>,
    deadline: Instant,
    budget: &Scratch<'_>,
) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut master = None;
    let mut pending = input.unwrap_or_default();
    let mut pipe: Option<File> = None;
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    let mut playback = None;
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    if let Some(script) = &case.script {
        if input.is_some() {
            let (reader, writer) = io::pipe()?;
            cmd.stdin(reader);
            if !pending.is_empty() {
                pipe = Some(File::from(OwnedFd::from(writer)));
            }
        }
        let (tty, state) = host::Playback::start(script, &mut cmd, input.is_some())?;
        master = Some(tty);
        playback = Some(state);
    }
    if case.env.contains_key("BTEST_TERMINAL") {
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let (tty, slave) = host::pair(true)?;
        #[cfg(target_os = "linux")]
        let (tty, slave) = host::pair()?;
        cmd.stdin(slave.try_clone()?).stdout(slave);
        master = Some(tty);
    }
    let pty = master.is_some();
    let mut group = Group(
        cmd.spawn()
            .map_err(|e| io::Error::other(format!("spawn: {e}")))?,
        false,
    );
    drop(cmd);
    let mut stdout = master.or_else(|| group.0.stdout.take().map(|v| File::from(OwnedFd::from(v))));
    let mut stderr = group.0.stderr.take().map(|v| File::from(OwnedFd::from(v)));
    for stream in [&stdout, &stderr, &pipe].into_iter().flatten() {
        host::nonblocking(stream.as_fd())?;
    }
    let prefix = match case.stdout {
        Stdout::Prefix(n) => Some(n),
        _ => None,
    };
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
            if group.0.try_wait()?.is_some() {
                status = Some(group.finish()?);
            }
        }
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        let previous = out.len();
        let drained = drain(&mut stdout, &mut out, prefix, pty)?;
        drain(&mut stderr, &mut err, None, false)?;
        let done = status.is_some() && drained && stderr.is_none();
        #[cfg(any(target_os = "macos", target_os = "freebsd"))]
        if let Some(p) = &mut playback {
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
                Err(e) => return Err(e),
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
                return Err(e);
            }
        }
    }
}
