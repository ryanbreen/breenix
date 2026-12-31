/// Timed-out waits in a row that may see the monotonic clock stand still before the
/// suite decides it has stopped. Each lasts at least a millisecond of a working clock,
/// so a clock that moves does not reach this many.
const CLOCK_STALL_WAKES: u32 = 1_000;

/// How a wait for a child ended.
enum Waited {
    /// It exited, with this wait status.
    Exited(i32),
    /// It was still running when the limit passed, after this many ms.
    TimedOut(u64),
    /// The monotonic clock stopped moving, this many ms in.
    ClockStopped(u64),
    /// waitpid failed.
    Failed(Error),
    /// It reported and published its judged frame for the stage's pictures: this message.
    Published([u8; 24]),
}

/// How often the live strip is redrawn while the runner waits for a case.
const FRAME_MS: i128 = 66;

/// Wait up to `limit_ms` after `start` for `pid` to exit, calling `frame` at intervals of
/// about `FRAME_MS` meanwhile. The runner sleeps in `poll` between checks rather than spinning:
/// on `report`, the case's report pipe, which is readable once the case has reported and
/// hung up once it has exited; on `window`, `published` and `stage`, whose requests to
/// draw the stage it serves; and otherwise until the next frame or the limit, or for 1 ms
/// once the case has reported.
/// A wait that timed out with the monotonic clock standing still counts towards
/// `CLOCK_STALL_WAKES`, which ends the wait as a stopped clock. (A poll's timeout runs on
/// that clock, so a stopped clock wakes the runner only through the pipes.)
/// With `adopts`, the case's orphans are the runner's to reap meanwhile, as they are init's: the
/// end of a PID namespace waits until each of its processes is reaped (pid_namespaces(7)).
fn wait_exit(pid: i32, adopts: bool, mut start: Option<i128>, limit_ms: u64, frame: &mut dyn FnMut(), window: Option<Fd>, published: Option<Fd>, mut report: Option<Fd>, mut stage: Option<(Fd, Fd)>, mut results: Option<&mut ResultPipe<'_>>) -> Waited {
    let case_clock = report.is_some();
    let mut awaiting_window = window.is_some();
    let mut excluded_before = 0;
    let mut last = monotonic_ns();
    let mut still = 0;
    let mut drawn = last;
    let mut timed_out = false;
    loop {
        if let Some(results) = results.as_mut() { results.drain(); }
        if awaiting_window {
            let mut bytes = [0u8; 8];
            if let Some(fd) = window {
                if io::read(fd, &mut bytes).ok() == Some(8) {
                    start = Some(u64::from_le_bytes(bytes) as i128);
                    excluded_before = screen::window_excluded();
                    awaiting_window = false;
                }
            }
        }
        if let Some(fd) = published {
            let mut message = [0u8; 24];
            if io::read(fd, &mut message).ok() == Some(24) {
                return Waited::Published(message);
            }
        }
        let mut status = 0;
        let reaped = match process::waitpid(if adopts { -1 } else { pid }, &mut status, WNOHANG) {
            Ok(done) if done.raw() as i32 == pid => return Waited::Exited(status),
            Ok(done) => done.raw() != 0,
            Err(error) => return Waited::Failed(error),
        };
        let now = monotonic_ns();
        let ms = if !case_clock { ms_since(start) } else { match (start, now) {
            (Some(start), Some(now)) => (now.saturating_sub(start) as u64)
                .saturating_sub(screen::excluded_ns(now as u64).saturating_sub(excluded_before)) / 1_000_000,
            _ => 0,
        }};
        // Observation has its own wall-clock supervision even while case time pauses.
        if case_clock && now.is_some_and(|now| screen::overdue(now as u64)) {
            return Waited::TimedOut(ms);
        }
        // Setup cannot outlive the existing 120-second progress watchdog. The
        // named case gets exactly limit_ms after its one-shot warm-up signal.
        let active_limit = if awaiting_window { 120_000 } else { limit_ms };
        if ms >= active_limit || (awaiting_window && ms_since(start) >= 120_000) {
            return Waited::TimedOut(ms);
        }
        // Another orphan may wait already, and is reaped before the runner sleeps.
        if reaped {
            continue;
        }
        if now.is_none() || (timed_out && now == last) {
            still += 1;
            if still >= CLOCK_STALL_WAKES {
                return Waited::ClockStopped(ms);
            }
        } else {
            still = 0;
            last = now;
        }
        let mut next_frame = FRAME_MS;
        if let (Some(now), Some(then)) = (now, drawn) {
            if now - then >= FRAME_MS * 1_000_000 {
                frame();
                drawn = Some(now);
            } else {
                next_frame = FRAME_MS - (now - then) / 1_000_000;
            }
        }
        let mut fds = [PollFd::new(Fd::from_raw(0), poll_events::POLLIN); 5];
        let mut n = 0;
        for fd in [report, published, window.filter(|_| awaiting_window), stage.map(|(r, _)| r), results.as_ref().and_then(|r| r.poll_fd())].into_iter().flatten() {
            fds[n] = PollFd::new(fd, poll_events::POLLIN);
            n += 1;
        }
        let timeout = if report.is_some() {
            (next_frame as u64).min(active_limit - ms).max(1)
        } else {
            1
        };
        let ready = io::poll(&mut fds[..n], timeout as i32).unwrap_or(0);
        timed_out = ready == 0;
        let woke = |fd: Fd| fds[..n].iter().any(|p| p.fd == fd.raw() as i32 && p.revents != 0);
        // Once the case has reported or exited, its report pipe stays readable: from then
        // on the exit is a waitpid away.
        if report.is_some_and(woke) {
            report = None;
        }
        // The case's live checks ask the runner to draw the stage; a closed pipe ends that.
        if let Some((requests, answers)) = stage.filter(|(r, _)| woke(*r)) {
            let served = read_message(requests).is_some_and(|m| write_message(answers, &crate::suite_stage::serve(&m)));
            if !served {
                stage = None;
            }
        }
    }
}
