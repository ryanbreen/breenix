//! The login screen (`docs/users/login.md`, "Desktop logins"): `bwm --greeter` and
//! bgreet, both run as the `greeter` account, and bdm's end of bgreet's socket.
//!
//! bdm forks bwm first, with a readiness pipe at descriptor 3, and starts bgreet once
//! bwm has presented its first desktop. bgreet gets one end of a socket pair at
//! descriptor 3; bdm writes the HELLO frame (what to show first and the accounts to
//! list) and then answers each request. bdm checks the password and sets a first or
//! renewed password here, as root (`bdm/auth.rs`); bgreet holds
//! a password only until it has sent it.
//!
//! Each greeter process writes to its own pipe, which bdm reads line by line and copies
//! to its own output, marked as the greeter's unless the line is that process's own
//! (`accounts::relayed`), and about `RELAY_RATE` bytes a second from each at most.
//! Either process exiting ends the pair, and bdm starts it again; five in a row that
//! each end within a minute of starting end bdm, as init's give-up rule would.
use super::auth::{self, Answer};
use super::{accounts, bdm_side, protocol, seat::{self, Seat}, signals};
use bu_accounts::Account;
use bu_login::session as login;
use libbreenix::errno::Errno;
use libbreenix::error::Error;
use libbreenix::io::{self, PollFd};
use libbreenix::process::{self, ForkResult};
use libbreenix::signal::{self, Sigaction};
use libbreenix::types::Fd;
use bdm_side::MAX_REQUEST;
use protocol::Reply;
use std::ffi::CString;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::net::UnixStream;

const BWM: &[u8] = b"/usr/bin/bwm\0";
const BGREET: &[u8] = b"/usr/bin/bgreet\0";
/// The descriptor the readiness pipe (bwm) or the socket (bgreet) arrives at.
const CHANNEL_FD: u64 = 3;
/// How long bwm has to present its first desktop.
const READY_MS: u64 = 10_000;
/// bdm's tick while the login screen runs: how often it reaps and checks for SIGTERM.
const TICK_MS: i32 = 100;
/// How long a greeter process has to exit after SIGTERM before SIGKILL.
const STOP_MS: u64 = 2_000;
/// The restart bound: `FAILURES` login screens in a row that each end within
/// `STABLE_MS` of starting end bdm. One that runs longer resets the count. `STABLE_MS`
/// is well past the longest start (bwm's `READY_MS` and each child's exec deadline), so
/// a start that fails slowly still counts.
const FAILURES: usize = 5;
const STABLE_MS: u64 = 60_000;
/// The longest greeter output line bdm keeps before it writes what it has.
const LINE_MAX: usize = 4096;
/// The settings bwm takes from bdm's own environment, as init gives them to it.
const PASSED: [&str; 6] = ["BREENIX_UI_CLOCK", "BREENIX_INPUT_DEVICES", "BREENIX_CONFIG_ROOT",
    "BREENIX_UI_SEED", "BREENIX_UI_MODE", "BREENIX_STARTUP_TRACE_DIR"];

/// How the login screen ended.
pub enum Outcome {
    /// An account logged in; `cmd` names how, for the authentication log.
    Session { name: String, cmd: &'static str },
    /// SIGTERM arrived.
    Stopped,
    /// The login screen could not be kept running.
    Failed(String),
}

fn now_ms() -> u64 {
    libbreenix::time::now_monotonic().map_or(0, |t| (t.as_nanos() / 1_000_000) as u64)
}

/// The greeter's environment: the login environment of the `greeter` account plus the
/// display settings bdm itself was given.
fn environment(greeter: &Account) -> Result<Vec<CString>, String> {
    let mut variables = login::login_environment(greeter, None);
    for key in PASSED {
        if let Some(value) = std::env::var_os(key) {
            let mut variable = format!("{key}=").into_bytes();
            variable.extend_from_slice(value.as_encoded_bytes());
            variables.push(String::from_utf8(variable).map_err(|_| format!("{key} is not UTF-8"))?);
        }
    }
    variables.into_iter().map(CString::new).collect::<Result<_, _>>().map_err(|_| "a NUL byte in the environment".into())
}

/// Fork `path` as `greeter`. The child resets SIGTERM, starts a new session, takes
/// `/dev/null` as input and `output` as output and error, gets `channel` at
/// `CHANNEL_FD`, closes descriptors above it (the seat's among them), becomes
/// `greeter` (its groups, group IDs, and user IDs, read back), and runs in `/`.
///
/// It returns once the child runs `path`: the child holds a close-on-exec pipe until
/// execve, so no caller sees a child of bdm's that is still root, and a child that
/// fails before execve is reaped here and reported.
fn spawn(path: &[u8], argv: &[&[u8]], env: &[CString], greeter: &Account, output: Fd, channel: Fd, seat: Fd) -> Result<u64, String> {
    let mut args: Vec<*const u8> = argv.iter().map(|a| a.as_ptr()).collect();
    args.push(core::ptr::null());
    let mut envp: Vec<*const u8> = env.iter().map(|v| v.as_ptr().cast()).collect();
    envp.push(core::ptr::null());
    let (exec_read, exec_write) = exec_pipe()?;
    let forked = process::fork().map_err(|e| format!("fork: {e:?}"));
    let forked = forked.inspect_err(|_| {
        let _ = (io::close(exec_read), io::close(exec_write));
    })?;
    match forked {
        ForkResult::Child => {
            let _ = signal::sigaction(signal::SIGTERM, Some(&Sigaction::default_action()), None);
            let _ = signal::sigprocmask(signal::SIG_SETMASK, Some(&0), None);
            // The byte goes first, so a full output pipe cannot keep bdm from learning of
            // the failure.
            let fail = |why: &str| -> ! {
                let _ = io::write(exec_write, b"!");
                eprintln!("[bdm] greeter child: {why}");
                process::exit(126)
            };
            if process::setsid().is_err() {
                fail("setsid");
            }
            let null = std::fs::File::open("/dev/null").map(|f| Fd::from_raw(f.into_raw_fd() as u64))
                .unwrap_or_else(|_| fail("/dev/null"));
            for (from, to) in [(null, Fd::STDIN), (output, Fd::STDOUT), (output, Fd::STDERR)] {
                if io::dup2(from, to).is_err() {
                    fail("dup2");
                }
            }
            // dup2 onto itself keeps close-on-exec, so that case clears it instead.
            let placed = if channel.raw() == CHANNEL_FD {
                io::fcntl_setfd(channel, 0).map(|_| ())
            } else {
                io::dup2(channel, Fd::from_raw(CHANNEL_FD)).map(|_| ())
            };
            if placed.is_err() {
                fail("channel descriptor");
            }
            for fd in (CHANNEL_FD + 1..1024u64.max(seat.raw() + 1)).filter(|&fd| fd != exec_write.raw()) {
                let _ = io::close(Fd::from_raw(fd));
            }
            if !super::core_limit::none() {
                fail("setrlimit RLIMIT_CORE");
            }
            if let Err(why) = login::take_identity(greeter) {
                fail(&why);
            }
            if std::env::set_current_dir("/").is_err() {
                fail("chdir /");
            }
            let _ = process::execve(path, args.as_ptr(), envp.as_ptr());
            fail("exec failed")
        }
        ForkResult::Parent(pid) => {
            let _ = io::close(exec_write);
            let outcome = exec_outcome(exec_read);
            let _ = io::close(exec_read);
            let name = String::from_utf8_lossy(path.strip_suffix(b"\0").unwrap_or(path)).into_owned();
            let why = match outcome {
                // On SIGTERM the caller stops the child it gets back.
                Exec::Started => return Ok(pid.raw()),
                Exec::Failed => format!("{name} did not start"),
                Exec::Late => format!("{name} did not reach exec within {READY_MS} ms"),
            };
            // SIGKILL ends the child even if something stopped it, so the reap cannot wait
            // on a stopped process.
            super::pids::kill(pid.raw(), signal::SIGKILL);
            while matches!(super::pids::wait(pid.raw(), 0), Err(4)) {}
            Err(why)
        }
    }
}

/// What the exec pipe told bdm about a child it forked.
enum Exec {
    /// The pipe closed at execve, or SIGTERM arrived first.
    Started,
    /// The child wrote its failure byte, or the pipe could not be read.
    Failed,
    /// Neither within `READY_MS`: something stopped or held the child before execve.
    Late,
}

/// Wait on the exec pipe's read end for at most `READY_MS`.
fn exec_outcome(read: Fd) -> Exec {
    let end = now_ms() + READY_MS;
    loop {
        if signals::stopping() {
            return Exec::Started;
        }
        let now = now_ms();
        if now >= end {
            return Exec::Late;
        }
        let mut fds = [PollFd { fd: read.raw() as i32, events: io::poll_events::POLLIN, revents: 0 }];
        // Only end of file means execve ran: any error fails closed, so no caller gets
        // a child that may still be root.
        match io::poll(&mut fds, (end - now).min(TICK_MS as u64) as i32) {
            Ok(n) if n > 0 => {}
            Ok(_) | Err(Error::Os(Errno::EINTR)) => continue,
            Err(_) => return Exec::Failed,
        }
        let mut byte = [0u8; 1];
        match io::read(read, &mut byte) {
            Ok(0) => return Exec::Started,
            Err(Error::Os(Errno::EINTR)) => continue,
            _ => return Exec::Failed,
        }
    }
}

/// A close-on-exec pipe whose write end sits above `CHANNEL_FD`, so placing a child's
/// channel there cannot close it.
fn exec_pipe() -> Result<(Fd, Fd), String> {
    let (read, write) = io::pipe2(io::status_flags::O_CLOEXEC).map_err(|e| format!("exec pipe: {e:?}"))?;
    let high = io::fcntl(write, io::fcntl_cmd::F_DUPFD_CLOEXEC, (CHANNEL_FD + 1) as i64);
    let _ = io::close(write);
    match high {
        Ok(fd) => Ok((read, Fd::from_raw(fd as u64))),
        Err(e) => {
            let _ = io::close(read);
            Err(format!("exec pipe: {e:?}"))
        }
    }
}

/// The bytes a relay writes in one second, finishing the read that crosses it. Past it
/// bdm leaves the rest in the pipe until the next second, so a process that floods its
/// output waits on its own writes and cannot keep bdm in a copy loop.
const RELAY_RATE: usize = 256 * 1024;

/// One greeter process's output, read a line at a time and copied to bdm's own output.
struct Relay {
    source: accounts::Source,
    read: std::fs::File,
    write: Fd,
    line: Vec<u8>,
    /// The second (by `now_ms`) the budget is for, and what it has copied in it.
    second: u64,
    copied: usize,
}

impl Relay {
    fn new(source: accounts::Source) -> Result<Relay, String> {
        let (read, write) = io::pipe2(io::status_flags::O_CLOEXEC).map_err(|e| format!("output pipe: {e:?}"))?;
        // Only bdm's end is nonblocking: a greeter process that writes while bdm is busy
        // waits for room rather than failing its write.
        if let Err(e) = io::fcntl(read, io::fcntl_cmd::F_SETFL, io::status_flags::O_NONBLOCK as i64) {
            let _ = (io::close(read), io::close(write));
            return Err(format!("output pipe: {e:?}"));
        }
        // SAFETY: the read end has one owner, this File.
        let file = unsafe { std::fs::File::from_raw_fd(read.raw() as i32) };
        Ok(Relay { source, read: file, write, line: Vec::new(), second: 0, copied: 0 })
    }

    /// Write the line held so far and clear it; counts the bytes against the budget.
    fn emit(&mut self) {
        let mut line = accounts::relayed(self.source, &self.line);
        line.push(b'\n');
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(&line);
        let _ = out.flush();
        self.copied += line.len();
        self.line.clear();
    }

    /// What this second's budget has left.
    fn room(&mut self) -> usize {
        let second = now_ms() / 1000;
        if second != self.second {
            self.second = second;
            self.copied = 0;
        }
        RELAY_RATE.saturating_sub(self.copied)
    }

    /// Whether bdm should wait for this relay's output: only while its budget has room,
    /// so a flood past the budget does not wake bdm's poll at once.
    fn wants(&mut self) -> bool {
        self.room() > 0
    }

    /// Copy what has arrived, up to this second's budget. The budget is read once, so a
    /// call that crosses into the next second still stops at one second's worth, and it
    /// counts the bytes bdm writes, so escaping and prefixes cannot multiply it.
    fn drain(&mut self) {
        let budget = self.room();
        let start = self.copied;
        let mut buffer = [0u8; 4096];
        while self.copied - start < budget {
            let n = match self.read.read(&mut buffer) {
                Ok(n @ 1..) => n,
                _ => return,
            };
            for &byte in &buffer[..n] {
                if byte == b'\n' {
                    self.emit();
                } else {
                    self.line.push(byte);
                    if self.line.len() >= LINE_MAX {
                        self.emit();
                    }
                }
            }
        }
    }
}

/// bwm's and bgreet's relays.
struct Relays {
    bwm: Relay,
    bgreet: Relay,
}

impl Relays {
    fn new() -> Result<Relays, String> {
        Ok(Relays { bwm: Relay::new(accounts::Source::Bwm)?, bgreet: Relay::new(accounts::Source::Bgreet)? })
    }

    fn drain(&mut self) {
        self.bwm.drain();
        self.bgreet.drain();
    }

    /// Poll entries for the relays whose budgets have room.
    fn poll_fds(&mut self) -> Vec<PollFd> {
        let mut fds = Vec::with_capacity(2);
        for relay in [&mut self.bwm, &mut self.bgreet] {
            if relay.wants() {
                fds.push(PollFd { fd: relay.read.as_raw_fd(), events: io::poll_events::POLLIN, revents: 0 });
            }
        }
        fds
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.drain();
        if !self.line.is_empty() {
            self.emit();
        }
        let _ = io::close(self.write);
    }
}

/// One running login screen: bwm, bgreet, and bdm's end of bgreet's socket.
struct Pair {
    bwm: u64,
    bgreet: u64,
    socket: UnixStream,
    /// What bgreet has sent and bdm has not yet answered: at most `INPUT_CAP` bytes in
    /// one allocation of that capacity, read into only up to it, so a reallocation
    /// leaves no copy of a password behind; a used frame's bytes are zeroed.
    input: Vec<u8>,
}

/// Room for two whole requests.
const INPUT_CAP: usize = 2 * (MAX_REQUEST + 2);

impl Pair {
    /// Drop the first `used` bytes of the input, zeroing where they and the moved rest were.
    fn consume(&mut self, used: usize) {
        let len = self.input.len();
        self.input.copy_within(used.., 0);
        auth::zero(&mut self.input[len - used..]);
        self.input.truncate(len - used);
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        auth::zero(&mut self.input);
    }
}

/// Wait for bwm's readiness byte on `ready`; an error when bwm exits, closes the pipe,
/// or takes longer than `READY_MS`, or when SIGTERM arrives.
fn wait_ready(ready: Fd, bwm: u64, relays: &mut Relays) -> Result<(), String> {
    let began = now_ms();
    loop {
        relays.drain();
        if let Ok(Some(status)) = super::pids::wait(bwm, process::WNOHANG) {
            return Err(format!("bwm exited before its first desktop, wait status {status}"));
        }
        let waited = now_ms().saturating_sub(began);
        if signals::stopping() {
            return Err("stopping".into());
        }
        if waited >= READY_MS {
            return Err(format!("bwm did not present a desktop within {READY_MS} ms"));
        }
        let mut fds = vec![PollFd { fd: ready.raw() as i32, events: io::poll_events::POLLIN, revents: 0 }];
        fds.extend(relays.poll_fds());
        if !matches!(io::poll(&mut fds, (READY_MS - waited).min(50) as i32), Ok(n) if n > 0) || fds[0].revents == 0 {
            continue;
        }
        let mut byte = [0u8; 1];
        match io::read(ready, &mut byte) {
            Ok(1) => return Ok(()),
            Err(Error::Os(Errno::EINTR)) => continue,
            _ => return Err("bwm closed its readiness pipe without presenting a desktop".into()),
        }
    }
}

/// Start bwm, wait for its first desktop, then start bgreet and send it HELLO.
fn start(greeter: &Account, env: &[CString], relays: &mut Relays, seat_fd: Fd, stopped: &mut Vec<u64>) -> Result<Pair, String> {
    let (ready, ready_write) = io::pipe2(io::status_flags::O_CLOEXEC).map_err(|e| format!("readiness pipe: {e:?}"))?;
    let mut bwm_env = env.to_vec();
    bwm_env.push(CString::new(format!("BREENIX_READY_FD={CHANNEL_FD}")).map_err(|_| "readiness variable")?);
    let bwm = spawn(BWM, &[b"bwm\0", b"--greeter\0"], &bwm_env, greeter, relays.bwm.write, ready_write, seat_fd);
    let _ = io::close(ready_write);
    let bwm = bwm.inspect_err(|_| {
        let _ = io::close(ready);
    })?;
    let ready_result = wait_ready(ready, bwm, relays);
    let _ = io::close(ready);
    if let Err(why) = ready_result {
        stopped.push(bwm);
        return Err(why);
    }
    let (ours, theirs) = UnixStream::pair().map_err(|e| format!("socket pair: {e}"))?;
    let theirs_fd = Fd::from_raw(theirs.as_raw_fd() as u64);
    let bgreet = spawn(BGREET, &[b"bgreet\0"], env, greeter, relays.bgreet.write, theirs_fd, seat_fd);
    drop(theirs);
    let bgreet = match bgreet {
        Ok(pid) => pid,
        Err(why) => {
            stopped.push(bwm);
            return Err(why);
        }
    };
    let mut pair = Pair { bwm, bgreet, socket: ours, input: Vec::with_capacity(INPUT_CAP) };
    let hello = pair.socket.set_nonblocking(true).map_err(|e| format!("socket: {e}"))
        .and_then(|()| send(&mut pair.socket, &auth::hello()));
    if let Err(why) = hello {
        stopped.extend([bwm, bgreet]);
        return Err(format!("HELLO: {why}"));
    }
    Ok(pair)
}

/// How long bgreet has to take a frame bdm writes.
const SEND_MS: u64 = 2_000;

/// Write `reply` to the (nonblocking) socket, waiting up to `SEND_MS` for room, so a
/// bgreet that stops reading cannot hold bdm.
fn send(socket: &mut UnixStream, reply: &Reply) -> Result<(), String> {
    let frame = bdm_side::encode_reply(reply);
    let end = now_ms() + SEND_MS;
    let mut sent = 0;
    while sent < frame.len() {
        match socket.write(&frame[sent..]) {
            Ok(0) => return Err("the socket closed".into()),
            Ok(n) => sent += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if now_ms() >= end || signals::stopping() {
                    return Err(format!("bgreet took no frame within {SEND_MS} ms"));
                }
                let mut fds = [PollFd { fd: socket.as_raw_fd(), events: io::poll_events::POLLOUT, revents: 0 }];
                let _ = io::poll(&mut fds, 20);
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(())
}

/// SIGTERM each of `pids`, then SIGKILL what is still running after `STOP_MS`, reaping
/// each.
fn stop(pids: &[u64]) {
    for &pid in pids {
        super::pids::kill(pid, signal::SIGTERM);
    }
    let end = now_ms() + STOP_MS;
    let mut left: Vec<u64> = pids.to_vec();
    while !left.is_empty() && now_ms() < end {
        left.retain(|&pid| matches!(super::pids::wait(pid, process::WNOHANG), Ok(None) | Err(4)));
        if !left.is_empty() {
            let _ = libbreenix::time::sleep_ms(10);
        }
    }
    for &pid in &left {
        super::pids::kill(pid, signal::SIGKILL);
        while matches!(super::pids::wait(pid, 0), Err(4)) {}
    }
}

/// What one look at the pair found.
enum Event {
    Nothing,
    /// A process of the pair exited, or the socket closed or broke the protocol.
    Lost(String),
    Done(Outcome),
}

/// Read what bgreet sent and answer each whole request.
fn serve(pair: &mut Pair, pending: &mut Option<auth::Renewal>) -> Event {
    let mut buffer = [0u8; 2048];
    loop {
        let room = INPUT_CAP - pair.input.len();
        if room == 0 {
            break;
        }
        match pair.socket.read(&mut buffer[..room.min(2048)]) {
            Ok(0) => return Event::Lost("bgreet closed its socket".into()),
            Ok(n) => {
                pair.input.extend_from_slice(&buffer[..n]);
                auth::zero(&mut buffer[..n]);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Event::Lost(format!("bgreet's socket: {e}")),
        }
    }
    loop {
        let (body, next) = match protocol::frame_at(&pair.input, MAX_REQUEST) {
            Ok(Some(found)) => found,
            Ok(None) => return Event::Nothing,
            Err(why) => return Event::Lost(format!("bgreet sent a bad frame: {why}")),
        };
        let answer = match bdm_side::parse_request(&pair.input[body]) {
            Ok(request) => auth::answer(request, pending),
            Err(why) => Answer::Broken(why),
        };
        pair.consume(next);
        match answer {
            Answer::Reply(reply) => {
                if let Err(e) = send(&mut pair.socket, &reply) {
                    return Event::Lost(format!("answer bgreet: {e}"));
                }
            }
            Answer::Quiet => {}
            Answer::Session { name, cmd } => {
                if let Err(e) = send(&mut pair.socket, &Reply::Accepted) {
                    println!("[bdm] tell bgreet the login was accepted: {e}");
                }
                return Event::Done(Outcome::Session { name, cmd });
            }
            Answer::Broken(why) => return Event::Lost(format!("bgreet sent a bad request: {why}")),
        }
    }
}

/// Watch the pair until it is lost, a login succeeds, or SIGTERM arrives.
fn watch(pair: &mut Pair, relays: &mut Relays) -> Event {
    let mut pending = None;
    loop {
        if signals::stopping() {
            return Event::Done(Outcome::Stopped);
        }
        relays.drain();
        for (pid, name) in [(pair.bwm, "bwm"), (pair.bgreet, "bgreet")] {
            if let Ok(Some(status)) = super::pids::wait(pid, process::WNOHANG) {
                return Event::Lost(format!("{name} exited, wait status {status}"));
            }
        }
        match serve(pair, &mut pending) {
            Event::Nothing => {}
            other => return other,
        }
        let mut fds = vec![PollFd { fd: pair.socket.as_raw_fd(), events: io::poll_events::POLLIN, revents: 0 }];
        fds.extend(relays.poll_fds());
        let _ = io::poll(&mut fds, TICK_MS);
    }
}

/// Run the login screen on `seat`, which is `greeter`'s, until an account logs in or
/// SIGTERM arrives. bwm's runtime directory is the greeter's while it runs.
pub fn run(seat: &Seat, greeter: &Account) -> Outcome {
    let env = match environment(greeter) {
        Ok(env) => env,
        Err(why) => return Outcome::Failed(why),
    };
    let mut relays = match Relays::new() {
        Ok(relays) => relays,
        Err(why) => return Outcome::Failed(why),
    };
    let mut failures = 0usize;
    loop {
        if signals::stopping() {
            return Outcome::Stopped;
        }
        let began = now_ms();
        if let Err(why) = seat::prepare_bwm(greeter) {
            return Outcome::Failed(why);
        }
        let mut stopped = Vec::new();
        let lost = match start(greeter, &env, &mut relays, seat.fd(), &mut stopped) {
            Ok(mut pair) => {
                println!("[bdm] greeter started");
                let event = watch(&mut pair, &mut relays);
                stop(&[pair.bgreet, pair.bwm]);
                // Anything else of the greeter's (bdm is its subreaper) ends too.
                super::session::end_processes();
                match event {
                    Event::Done(outcome) => {
                        relays.drain();
                        return outcome;
                    }
                    Event::Lost(why) => why,
                    Event::Nothing => String::new(),
                }
            }
            Err(why) => {
                stop(&stopped);
                super::session::end_processes();
                why
            }
        };
        relays.drain();
        if signals::stopping() {
            return Outcome::Stopped;
        }
        failures = if now_ms().saturating_sub(began) < STABLE_MS { failures + 1 } else { 1 };
        println!("[bdm] greeter ended: {lost}");
        if failures >= FAILURES {
            return Outcome::Failed(format!(
                "the login screen failed {FAILURES} times in a row, each within {} s of starting",
                STABLE_MS / 1000
            ));
        }
    }
}
