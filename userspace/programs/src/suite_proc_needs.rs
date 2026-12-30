//! Process interface cases for the users suite: pipe capacity (fcntl(2)
//! F_SETPIPE_SZ, pipe(7)), pidfds (pidfd_open(2), pidfd_send_signal(2),
//! waitid(2) P_PIDFD), process accounting (acct(2), acct(5)), the
//! Ctrl-Alt-Del switch (reboot(2), proc_sys_kernel(5)), and
//! /proc/<pid>/oom_score_adj (proc_pid_oom_score_adj(5)); and what one user may
//! have in flight (unix(7)), what fork copies, who is told of an adopted child
//! (PR_SET_CHILD_SUBREAPER(2const)), and a file lock that a signal interrupts
//! (signal(7)). Constants are the rust-lang libc crate's.
use super::{
    as_account, as_user, become_account, close, ok, open, pid, refused, sc, wait, want, write_fd, Checked, Dir, A,
    EACCES, EPERM, ESRCH, O_CLOEXEC, O_RDONLY, O_RDWR, O_WRONLY, SIGTERM,
};
use breenix_suite::suite::CaseResult;
use libbreenix::process::{self, ForkResult};
use libbreenix::signal::{self, Itimerval, Sigaction, Timeval, ITIMER_REAL, SA_RESTART};
use libbreenix::syscall::nr;
use std::sync::atomic::{AtomicI64, Ordering};

const ENOENT: i64 = 2;
const EBADF: i64 = 9;
const ECHILD: i64 = 10;
const EAGAIN: i64 = 11;
const EBUSY: i64 = 16;
const EISDIR: i64 = 21;
const EINVAL: i64 = 22;

const PR_SET_DUMPABLE: u64 = 4;
const O_NONBLOCK: u64 = 0o4000;
const F_GETFD: u64 = 1;
const F_GETFL: u64 = 3;
const FD_CLOEXEC: i64 = 1;
const F_SETPIPE_SZ: u64 = 1031;
const F_GETPIPE_SZ: u64 = 1032;
const POLLIN: i16 = 0x1;
const POLLHUP: i16 = 0x10;
const P_PIDFD: u64 = 3;
const WNOHANG: u64 = 1;
const WEXITED: u64 = 4;
const CLD_KILLED: i32 = 2;
const SI_USER: i32 = 0;
const SI_QUEUE: i32 = -1;
const SIGUSR1: i32 = 10;
/// pidfd_open(2) PIDFD_THREAD (O_EXCL) and pidfd_send_signal(2)'s scope flags.
const PIDFD_THREAD: u64 = 0o200;
const PIDFD_SIGNAL_THREAD: u64 = 1;
const PIDFD_SIGNAL_THREAD_GROUP: u64 = 2;
const PIDFD_SIGNAL_PROCESS_GROUP: u64 = 4;
const EINTR: i64 = 4;
const ENFILE: i64 = 23;
const ETOOMANYREFS: i64 = 109;
const SIGALRM: i32 = 14;
/// Breenix's own number: 36 is ENOSYS here.
const PR_SET_CHILD_SUBREAPER: u64 = 36;
const P_PID: u64 = 1;
const WNOWAIT: u64 = 0x0100_0000;
const WNOTHREAD: u64 = 0x2000_0000;
const RLIMIT_NOFILE: u64 = 7;
/// The pseudo-terminal master and the requests that unlock it, number its
/// slave, and make it the caller's controlling terminal (ioctl_tty(2)).
const O_NOCTTY: u64 = 0o400;
const TIOCSPTLCK: u64 = 0x4004_5431;
const TIOCGPTN: u64 = 0x8004_5430;
const TIOCSCTTY: u64 = 0x540e;
/// reboot(2): the magic numbers and the Ctrl-Alt-Del commands.
const MAGIC1: u64 = 0xfee1_dead;
const MAGIC2: u64 = 672_274_793;
const MAGIC2B: u64 = 85_072_278;
const CAD_ON: u64 = 0x89ab_cdef;
const CAD_OFF: u64 = 0;
/// acct(5): the record length and the ac_flag bits.
const RECORD: usize = 64;
const AFORK: u8 = 0x01;
const ASU: u8 = 0x02;
const AXSIG: u8 = 0x10;

/// A descriptor closed when the case ends however it ends.
struct Owned(i64);

impl Drop for Owned {
    fn drop(&mut self) {
        close(self.0);
    }
}

/// A child that waits for its parent to close `hold`, killed and reaped if
/// the case ends first.
struct Child {
    pid: i32,
    hold: Option<Owned>,
}

impl Child {
    fn start() -> Result<Child, String> {
        let [r, w] = pipe(0)?;
        match process::fork().map_err(|e| format!("fork: {e:?}"))? {
            ForkResult::Child => {
                close(w);
                let mut byte = [0u8; 1];
                sc(nr::READ, &[r as u64, byte.as_mut_ptr() as u64, 1]);
                process::exit(0)
            }
            ForkResult::Parent(child) => {
                close(r);
                Ok(Child { pid: child.raw() as i32, hold: Some(Owned(w)) })
            }
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        self.hold.take();
        if self.pid != 0 {
            super::kill(self.pid, 9);
            let _ = wait(self.pid);
        }
    }
}

fn pipe(flags: u64) -> Result<[i64; 2], String> {
    let mut fds = [0i32; 2];
    ok("pipe2", sc(nr::PIPE2, &[fds.as_mut_ptr() as u64, flags]))?;
    Ok(fds.map(i64::from))
}

fn fcntl(fd: i64, cmd: u64, arg: u64) -> i64 {
    sc(nr::FCNTL, &[fd as u64, cmd, arg])
}

fn read_fd(fd: i64, buf: &mut [u8]) -> i64 {
    sc(nr::READ, &[fd as u64, buf.as_mut_ptr() as u64, buf.len() as u64])
}

/// poll(2) for POLLIN on one descriptor for up to `ms` milliseconds: the
/// returned events, or the error.
pub(super) fn poll_in(fd: i64, ms: u64) -> Result<i16, String> {
    #[repr(C)]
    struct PollFd {
        fd: i32,
        events: i16,
        revents: i16,
    }
    let mut p = PollFd { fd: fd as i32, events: POLLIN, revents: 0 };
    let timeout = [ms / 1000, (ms % 1000) * 1_000_000];
    let n = ok("ppoll", sc(nr::PPOLL, &[&mut p as *mut PollFd as u64, 1, timeout.as_ptr() as u64, 0, 8]))?;
    Ok(if n == 0 { 0 } else { p.revents })
}

fn pidfd_open(pid: i32, flags: u64) -> i64 {
    sc(nr::PIDFD_OPEN, &[pid as i64 as u64, flags])
}

/// pidfd_send_signal(2), with a siginfo of `(si_signo, si_code)` when given.
fn send(fd: i64, sig: i32, info: Option<(i32, i32)>, flags: u64) -> i64 {
    let mut siginfo = [0i32; 32];
    let ptr = match info {
        Some((signo, code)) => {
            siginfo[0] = signo;
            siginfo[2] = code;
            siginfo.as_ptr() as u64
        }
        None => 0,
    };
    sc(nr::PIDFD_SEND_SIGNAL, &[fd as u64, sig as u64, ptr, flags])
}

/// waitid(P_PIDFD, fd, ...): the return and the siginfo's si_pid, si_code,
/// and si_status.
fn waitid(fd: i64, options: u64) -> (i64, [i32; 3]) {
    let mut info = [0i32; 32];
    let ret = sc(nr::WAITID, &[P_PIDFD, fd as u64, info.as_mut_ptr() as u64, options, 0]);
    (ret, [info[4], info[2], info[6]])
}

/// pipe(7) and fcntl(2): a pipe holds 65536 bytes until F_SETPIPE_SZ sets a
/// power-of-two number of pages; the capacity binds writes, a shrink below
/// the queued bytes is EBUSY, and a user stays within pipe-max-size, and with
/// all their pipes within pipe-user-pages-soft and pipe-user-pages-hard.
pub(super) fn pipe_size() -> CaseResult {
    let [r, w] = pipe(O_NONBLOCK)?;
    let (r, w) = (Owned(r), Owned(w));
    want(fcntl(r.0, F_GETPIPE_SZ, 0) == 65536, "a new pipe holds 65536 bytes")?;
    want(fcntl(w.0, F_SETPIPE_SZ, 5000) == 8192, "5000 bytes rounds up to two pages")?;
    want(fcntl(r.0, F_GETPIPE_SZ, 0) == 8192, "both ends report the new capacity")?;
    let block = [7u8; 8192];
    want(write_fd(w.0, &block) == 8192, "8192 bytes fit")?;
    refused("a write past the capacity", write_fd(w.0, b"x"), EAGAIN)?;
    refused("a shrink below the queued bytes", fcntl(w.0, F_SETPIPE_SZ, 4096), EBUSY)?;
    want(fcntl(w.0, F_SETPIPE_SZ, 12289) == 16384, "12289 bytes rounds up to four pages")?;
    want(write_fd(w.0, b"tail") == 4, "a grown pipe takes more")?;
    let mut got = vec![0u8; 9000];
    let n = read_fd(r.0, &mut got);
    want(n == 8196 && got[..8192] == block && &got[8192..8196] == b"tail", format!("read back {n} bytes in order"))?;
    refused("a size past 2^31", fcntl(w.0, F_SETPIPE_SZ, u32::MAX as u64), EINVAL)?;
    want(fcntl(w.0, F_SETPIPE_SZ, 1_048_577) == 2_097_152, "root may pass pipe-max-size")?;
    let max = std::fs::read_to_string("/proc/sys/fs/pipe-max-size").map_err(|e| format!("pipe-max-size: {e}"))?;
    want(max == "1048576\n", format!("pipe-max-size reads {max:?}"))?;
    let null = Owned(ok("open /dev/null", open("/dev/null", O_RDONLY | O_CLOEXEC, 0))?);
    refused("F_GETPIPE_SZ on a device", fcntl(null.0, F_GETPIPE_SZ, 0), EBADF)?;
    as_user(A, || {
        let [r, w] = pipe(0)?;
        let (_r, w) = (Owned(r), Owned(w));
        refused("a user past pipe-max-size", fcntl(w.0, F_SETPIPE_SZ, 1_048_577), EPERM)?;
        want(fcntl(w.0, F_SETPIPE_SZ, 1_048_576) == 1_048_576, "a user may reach pipe-max-size")
    })?;
    let (soft, hard) = ("/proc/sys/fs/pipe-user-pages-soft", "/proc/sys/fs/pipe-user-pages-hard");
    want(read_adj(soft)? == "16384\n" && read_adj(hard)? == "0\n", "the limits' defaults")?;
    ok("root sets the soft limit", write_text(soft, "20"))?;
    ok("root sets the hard limit", write_text(hard, "24"))?;
    let result = as_user(A, || {
        let pipes = [pipe(0)?, pipe(0)?, pipe(0)?, pipe(0)?, pipe(0)?].map(|ends| ends.map(Owned));
        let sizes = pipes.each_ref().map(|[r, _]| fcntl(r.0, F_GETPIPE_SZ, 0));
        want(sizes == [65536, 8192, 8192, 8192, 8192], format!("pipes past the soft limit hold {sizes:?}"))?;
        refused("a user growing a pipe past the limit", fcntl(pipes[1][0].0, F_SETPIPE_SZ, 16384), EPERM)?;
        let mut fds = [0i32; 2];
        refused("a pipe past the hard limit", sc(nr::PIPE2, &[fds.as_mut_ptr() as u64, 0]), ENFILE)?;
        drop(pipes);
        let [r, _w] = pipe(0)?.map(Owned);
        want(fcntl(r.0, F_GETPIPE_SZ, 0) == 65536, "closed pipes no longer count")
    });
    let root = pipe(0).map(|ends| ends.map(Owned)).and_then(|[r, _w]| {
        want(fcntl(r.0, F_SETPIPE_SZ, 1_048_576) == 1_048_576, "the limits do not hold for root")
    });
    ok("restoring the soft limit", write_text(soft, "16384"))?;
    ok("restoring the hard limit", write_text(hard, "0"))?;
    root?;
    result
}

/// unix(7) ETOOMANYREFS: a user has as many descriptors in flight as
/// RLIMIT_NOFILE, and one message past it.
pub(super) fn rights_in_flight() -> CaseResult {
    as_user(A, || {
        let limit = [16u64, 16];
        ok("prlimit", sc(nr::PRLIMIT64, &[0, RLIMIT_NOFILE, limit.as_ptr() as u64, 0]))?;
        let mut ends = [0i32; 2];
        // AF_UNIX, SOCK_DGRAM.
        ok("socketpair", sc(nr::SOCKETPAIR, &[1, 2 | O_NONBLOCK, 0, ends.as_mut_ptr() as u64]))?;
        let [a, b] = ends.map(|fd| Owned(i64::from(fd)));
        let byte = [b'x'];
        let iov = [byte.as_ptr() as u64, 1];
        // struct cmsghdr for SOL_SOCKET SCM_RIGHTS and one descriptor, standard input.
        let control = [20u64, 1 | 1 << 32, 0];
        let msg = [0, 0, iov.as_ptr() as u64, 1, control.as_ptr() as u64, 24, 0];
        let send = || sc(nr::SENDMSG, &[a.0 as u64, msg.as_ptr() as u64, 0]);
        for n in 1..=17 {
            want(send() == 1, format!("descriptor {n} in flight"))?;
        }
        refused("an 18th descriptor in flight", send(), ETOOMANYREFS)?;
        want(write_fd(a.0, b"x") == 1, "a message without one still goes")?;
        drop(b);
        drop(a);
        ok("socketpair", sc(nr::SOCKETPAIR, &[1, 2 | O_NONBLOCK, 0, ends.as_mut_ptr() as u64]))?;
        let [a, _b] = ends.map(|fd| Owned(i64::from(fd)));
        want(sc(nr::SENDMSG, &[a.0 as u64, msg.as_ptr() as u64, 0]) == 1, "closed with their socket, they are not in flight")
    })
}

/// fork(2): the child has the parent's memory, also where mprotect(2) allows no
/// access until later.
pub(super) fn fork_protected() -> CaseResult {
    const LEN: u64 = 3 * 4096;
    let protect = |at: u64, prot: u64| ok("mprotect", sc(nr::MPROTECT, &[at, LEN, prot])).map(drop);
    as_account(None, || {
        // PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS.
        let at = ok("mmap", sc(nr::MMAP, &[0, LEN, 3, 0x22, -1i64 as u64, 0]))? as u64;
        let bytes = at as *mut u8;
        // The mapping is LEN bytes, of which these are the first and the last page.
        let set = |a: u8, b: u8| unsafe { bytes.write_volatile(a); bytes.add(8192).write_volatile(b) };
        let get = || unsafe { [bytes.read_volatile(), bytes.add(4096).read_volatile(), bytes.add(8192).read_volatile()] };
        set(7, 9);
        protect(at, 0)?;
        let status = match process::fork().map_err(|e| format!("fork: {e:?}"))? {
            ForkResult::Child => {
                let fine = protect(at, 3).is_ok() && get() == [7, 0, 9];
                set(1, 2);
                process::exit(i32::from(!(fine && get() == [1, 0, 2])))
            }
            ForkResult::Parent(child) => wait(child.raw() as i32)?,
        };
        want(status == 0, format!("the child found other bytes: status {status:#x}"))?;
        protect(at, 3)?;
        want(get() == [7, 0, 9], "the parent's bytes are as they were")
    })
}

/// PR_SET_CHILD_SUBREAPER(2const): a subreaper that already waits is told of a
/// child that had ended before it was adopted. So is a thread that waits for its
/// own children only (wait(2), __WNOTHREAD), when another thread leaves it one.
pub(super) fn adopted_ended() -> CaseResult {
    as_account(None, || {
        let fork = || process::fork().map_err(|e| format!("fork: {e:?}"));
        ok("prctl", sc(nr::PRCTL, &[PR_SET_CHILD_SUBREAPER, 1]))?;
        let [r, w] = pipe(0)?.map(Owned);
        let ForkResult::Parent(first) = fork()? else {
            // It stays, so that only the adoption can wake the subreaper.
            drop(w);
            if let Ok(ForkResult::Child) = fork() {
                let Ok(ForkResult::Parent(ended)) = fork() else { process::exit(7) };
                let mut info = [0i32; 32];
                let info = info.as_mut_ptr() as u64;
                sc(nr::WAITID, &[P_PID, ended.raw() as u64, info, WEXITED | WNOWAIT, 0]);
                std::thread::sleep(std::time::Duration::from_millis(100));
                process::exit(0);
            }
            read_fd(r.0, &mut [0]);
            process::exit(0)
        };
        drop(r);
        // SIGALRM ends a wait that nothing wakes.
        signal::alarm(10);
        let mut status = 0;
        let who = ok("wait4", sc(nr::WAIT4, &[-1i64 as u64, &mut status as *mut i32 as u64, 0, 0]))?;
        signal::alarm(0);
        want(who != first.raw() as i64 && status == 7 << 8, format!("the wait ended with {who}, status {status:#x}"))?;
        // `first` is a child of this thread. The other thread's child ends, and
        // then the thread does.
        let other = std::thread::spawn(|| {
            let Ok(ForkResult::Parent(ended)) = process::fork() else { process::exit(8) };
            let mut info = [0i32; 32];
            sc(nr::WAITID, &[P_PID, ended.raw() as u64, info.as_mut_ptr() as u64, WEXITED | WNOWAIT, 0]);
            std::thread::sleep(std::time::Duration::from_millis(100));
        });
        signal::alarm(10);
        let who = ok("wait4", sc(nr::WAIT4, &[-1i64 as u64, &mut status as *mut i32 as u64, WNOTHREAD, 0]))?;
        signal::alarm(0);
        want(other.join().is_ok(), "the other thread ended")?;
        want(who != first.raw() as i64 && status == 8 << 8, format!("the wait ended with {who}, status {status:#x}"))?;
        drop(w);
        wait(first.raw() as i32).map(drop)
    })
}

/// Where `on_alarm` reports.
static ALARMS: AtomicI64 = AtomicI64::new(-1);

extern "C" fn on_alarm(_: i32) {
    write_fd(ALARMS.load(Ordering::Relaxed), b"a");
}

/// signal(7): flock(2) goes on after a handler set with SA_RESTART, and ends
/// with EINTR after another.
pub(super) fn flock_restart() -> CaseResult {
    const LOCK_EX: u64 = 2;
    const LOCK_UN: u64 = 8;
    let dir = Dir::new("flock", 0o755, 0, 0)?;
    let path = dir.path("lock");
    // O_CREAT.
    let open_lock = || ok("open", open(&path, O_RDWR | O_CLOEXEC | 0o100, 0o644)).map(Owned);
    let flock = |fd: &Owned, operation: u64| sc(nr::FLOCK, &[fd.0 as u64, operation]);
    let ours = open_lock()?;
    ok("flock", flock(&ours, LOCK_EX))?;
    let [r, w] = pipe(0)?.map(Owned);
    match process::fork().map_err(|e| format!("fork: {e:?}"))? {
        ForkResult::Child => {
            ALARMS.store(w.0, Ordering::Relaxed);
            // An alarm may come before the wait for the lock has begun. So they go
            // on, and one of the next finds it waiting.
            let alarms = |tv_usec: i64| {
                let every = || Timeval { tv_sec: 0, tv_usec };
                signal::setitimer(ITIMER_REAL, &Itimerval { it_interval: every(), it_value: every() }, None).is_ok()
            };
            let wait_for_lock = |flags: u64| {
                let theirs = open_lock().unwrap_or(Owned(-1));
                let mut action = Sigaction::new(on_alarm);
                action.flags |= flags;
                let set = signal::sigaction(SIGALRM, Some(&action), None).is_ok() && alarms(50_000);
                let result = if set { flock(&theirs, LOCK_EX) } else { -1 };
                alarms(0);
                result
            };
            let first = wait_for_lock(0);
            write_fd(w.0, b"b");
            let second = wait_for_lock(SA_RESTART);
            process::exit(i32::from(first != -EINTR) | i32::from(second != 0) << 1)
        }
        ForkResult::Parent(child) => {
            drop(w);
            let next = || {
                let mut byte = [0];
                (read_fd(r.0, &mut byte) == 1).then_some(byte[0])
            };
            // The first wait ends at an alarm, or here after 5 seconds of them. The
            // second has gone on after an alarm by the third that follows.
            let _ = (0..100).find(|_| next() != Some(b'a'));
            for _ in 0..3 {
                next();
            }
            ok("flock", flock(&ours, LOCK_UN))?;
            let status = wait(child.raw() as i32)?;
            want(status == 0, format!("status {status:#x}: 1 is no EINTR, 2 is no restart"))?;
            Ok(())
        }
    }
}

/// pidfd_open(2), pidfd_send_signal(2), and waitid(2) P_PIDFD on a child.
pub(super) fn pidfd() -> CaseResult {
    refused("pidfd_open(0)", pidfd_open(0, 0), EINVAL)?;
    refused("pidfd_open with an unknown flag", pidfd_open(pid(), 1), EINVAL)?;
    let own = Owned(ok("pidfd_open of itself", pidfd_open(pid(), 0))?);
    refused("waitid for itself", waitid(own.0, WEXITED).0, ECHILD)?;
    let tid = sc(nr::GETTID, &[]) as i32;
    let thread = Owned(ok("pidfd_open PIDFD_THREAD of its own thread", pidfd_open(tid, PIDFD_THREAD))?);
    want(poll_in(thread.0, 0)? == 0, "a running thread's pidfd is not readable")?;
    ok("signal 0 to its own thread", send(thread.0, 0, None, 0))?;
    let led = std::thread::spawn(|| {
        let tid = sc(nr::GETTID, &[]) as i32;
        let thread = Owned(pidfd_open(tid, PIDFD_THREAD));
        send(thread.0, 0, None, PIDFD_SIGNAL_PROCESS_GROUP)
    });
    refused("the process group of a thread that leads none", led.join().unwrap_or(0), ESRCH)?;
    let mut child = Child::start()?;
    let fd = Owned(ok("pidfd_open", pidfd_open(child.pid, 0))?);
    want(fcntl(fd.0, F_GETFD, 0) == FD_CLOEXEC, "a pidfd is close-on-exec")?;
    want(fcntl(fd.0, F_GETFL, 0) & 3 == O_RDWR as i64, "a pidfd is open for reading and writing")?;
    want(poll_in(fd.0, 0)? == 0, "a running child's pidfd is not readable")?;
    let nb = Owned(ok("pidfd_open nonblocking", pidfd_open(child.pid, O_NONBLOCK))?);
    want(fcntl(nb.0, F_GETFL, 0) & O_NONBLOCK as i64 != 0, "PIDFD_NONBLOCK sets O_NONBLOCK")?;
    refused("waitid on a nonblocking pidfd", waitid(nb.0, WEXITED).0, EAGAIN)?;
    let (ret, [who, ..]) = waitid(fd.0, WEXITED | WNOHANG);
    want(ret == 0 && who == 0, format!("WNOHANG finds nothing yet: {ret}, pid {who}"))?;
    refused("si_signo other than the signal", send(fd.0, SIGTERM, Some((SIGUSR1, SI_QUEUE)), 0), EINVAL)?;
    refused("a kill-style siginfo to another process", send(fd.0, 0, Some((0, SI_USER)), 0), EPERM)?;
    ok("PIDFD_SIGNAL_THREAD", send(fd.0, 0, None, PIDFD_SIGNAL_THREAD))?;
    ok("PIDFD_SIGNAL_THREAD_GROUP", send(fd.0, 0, None, PIDFD_SIGNAL_THREAD_GROUP))?;
    refused("two scope flags", send(fd.0, 0, None, PIDFD_SIGNAL_THREAD | PIDFD_SIGNAL_THREAD_GROUP), EINVAL)?;
    refused("an unknown flag", send(fd.0, 0, None, 8), EINVAL)?;
    let by_thread = Owned(ok("pidfd_open PIDFD_THREAD of the child", pidfd_open(child.pid, PIDFD_THREAD))?);
    let hold = child.hold.as_ref().map_or(-1, |h| h.0);
    refused("a pipe as the pidfd", send(hold, 0, None, 0), EBADF)?;
    ok("SIGTERM through the pidfd", send(fd.0, SIGTERM, None, 0))?;
    want(poll_in(fd.0, 5000)? == POLLIN, "the pidfd is readable once the child has exited")?;
    want(poll_in(by_thread.0, 0)? == POLLIN, "the child's thread pidfd is readable once it has exited")?;
    let (ret, [who, code, status]) = waitid(fd.0, WEXITED);
    ok("waitid P_PIDFD", ret)?;
    want(
        who == child.pid && code == CLD_KILLED && status == SIGTERM,
        format!("waitid reported pid {who}, code {code}, status {status}"),
    )?;
    child.pid = 0;
    refused("waitid again", waitid(fd.0, WEXITED).0, ECHILD)?;
    refused("a signal after the reap", send(fd.0, 0, None, 0), ESRCH)?;
    want(poll_in(fd.0, 0)? == POLLIN | POLLHUP, "a reaped child's pidfd is readable and hung up")?;
    refused("pidfd_open of a reaped process", pidfd_open(who, 0), ESRCH)?;
    Ok(())
}

fn acct(path: Option<&str>) -> i64 {
    let c = path.map(super::cpath);
    sc(nr::ACCT, &[c.as_ref().map_or(0, |c| c.as_ptr() as u64)])
}

fn u32_at(record: &[u8], at: usize) -> u32 {
    u32::from_ne_bytes(record[at..at + 4].try_into().unwrap())
}

/// Fork a child that runs `f` and exits with what it returns; its PID once
/// it has been reaped.
fn exited_child(f: impl FnOnce() -> i32) -> Result<i32, String> {
    match process::fork().map_err(|e| format!("fork: {e:?}"))? {
        ForkResult::Child => process::exit(f()),
        ForkResult::Parent(child) => {
            let pid = child.raw() as i32;
            wait(pid)?;
            Ok(pid)
        }
    }
}

/// A child that leads a new session with a pseudo-terminal as its
/// controlling terminal, exiting with the terminal's number, or 255 when it
/// could not set one up.
fn session_leader() -> i32 {
    let ioctl = |fd: i64, request: u64, arg: u64| sc(nr::IOCTL, &[fd as u64, request, arg]);
    if sc(nr::SETSID, &[]) < 0 {
        return 255;
    }
    let master = open("/dev/ptmx", O_RDWR | O_NOCTTY, 0);
    let (unlock, mut n) = (0i32, 0u32);
    if master < 0
        || ioctl(master, TIOCSPTLCK, &unlock as *const i32 as u64) < 0
        || ioctl(master, TIOCGPTN, &mut n as *mut u32 as u64) < 0
        || n >= 255
    {
        return 255;
    }
    let slave = open(&format!("/dev/pts/{n}"), O_RDWR | O_NOCTTY, 0);
    if slave < 0 || ioctl(slave, TIOCSCTTY, 0) < 0 {
        return 255;
    }
    n as i32
}

/// acct(2) and acct(5): root turns accounting on and off; each process that
/// ends meanwhile appends a version 3 record.
pub(super) fn acct_records() -> CaseResult {
    let dir = Dir::new("acct", 0o755, 0, 0)?;
    refused("acct of a missing file", acct(Some(&dir.path("missing"))), ENOENT)?;
    refused("acct of a directory", acct(Some(&dir.path)), EISDIR)?;
    refused("acct of a device", acct(Some("/dev/null")), EACCES)?;
    as_user(A, || refused("acct as a user", acct(None), EPERM))?;
    let file = dir.file("pacct", 0, 0, 0o600, b"")?;
    ok("acct on", acct(Some(&file)))?;
    let plain = exited_child(|| 3);
    // A child that uses its privilege: a pipe past pipe-max-size.
    let privileged = exited_child(|| {
        let Ok([_, w]) = pipe(0) else { return 1 };
        if fcntl(w, F_SETPIPE_SZ, 1_048_577) < 0 { 1 } else { 0 }
    });
    // The session leader's pseudo-terminal number comes back as its status.
    let leader = process::fork().map_err(|e| format!("fork: {e:?}")).and_then(|fork| match fork {
        ForkResult::Child => process::exit(session_leader()),
        ForkResult::Parent(child) => {
            let pid = child.raw() as i32;
            wait(pid).map(|status| (pid, (status >> 8) & 0xff))
        }
    });
    let off = acct(None);
    let (plain, privileged, (leader, pts)) = (plain?, privileged?, leader?);
    ok("acct off", off)?;
    want(pts != 255, "the session leader could not take a pseudo-terminal")?;
    let after = exited_child(|| 0)?;
    let bytes = std::fs::read(&file).map_err(|e| format!("reading the accounting file: {e}"))?;
    want(bytes.len() % RECORD == 0, format!("{} bytes is not a whole number of records", bytes.len()))?;
    let find = |pid: i32| bytes.chunks_exact(RECORD).find(|r| u32_at(r, 16) == pid as u32);
    want(find(after).is_none(), "a process that ended after acct(NULL) has a record")?;
    let comm = std::fs::read_to_string("/proc/self/comm").map_err(|e| format!("comm: {e}"))?;
    let rec = find(plain).ok_or(format!("no record for pid {plain}"))?;
    let name_len = rec[48..64].iter().position(|&b| b == 0).unwrap_or(16);
    want(rec[1] == 3, format!("ac_version {}", rec[1]))?;
    want(rec[0] & (AFORK | ASU | AXSIG) == AFORK, format!("ac_flag {:#x} for a fork that exits", rec[0]))?;
    want(u32_at(rec, 4) == 3 << 8, format!("ac_exitcode {:#x} for exit(3)", u32_at(rec, 4)))?;
    want(u32_at(rec, 8) == 0 && u32_at(rec, 20) == pid() as u32, "ac_uid and ac_ppid")?;
    want(u32_at(rec, 24) != 0, "ac_btime is set")?;
    want(&rec[48..48 + name_len] == comm.trim_end().as_bytes(), format!("ac_comm {:?}", &rec[48..64]))?;
    let rec = find(privileged).ok_or(format!("no record for pid {privileged}"))?;
    want(rec[0] & ASU != 0, format!("ac_flag {:#x} lacks ASU after a privileged operation", rec[0]))?;
    // ac_tty: major 136 (the pseudo-terminal slaves) in the high byte.
    let rec = find(leader).ok_or(format!("no record for pid {leader}"))?;
    let tty = u16::from_ne_bytes([rec[2], rec[3]]);
    want(tty == (136 << 8) | pts as u16, format!("ac_tty {tty:#x} for a session leader on /dev/pts/{pts}"))?;
    Ok(())
}

fn reboot(magic2: u64, command: u64) -> i64 {
    sc(nr::REBOOT, &[MAGIC1, magic2, command])
}

fn write_text(path: &str, text: &str) -> i64 {
    let fd = open(path, O_WRONLY | O_CLOEXEC, 0);
    if fd < 0 {
        return fd;
    }
    let ret = write_fd(fd, text.as_bytes());
    close(fd);
    ret
}

const CAD: &str = "/proc/sys/kernel/ctrl-alt-del";

fn cad() -> Result<String, String> {
    std::fs::read_to_string(CAD).map_err(|e| format!("reading {CAD}: {e}"))
}

/// reboot(2) CAD_ON and CAD_OFF and proc_sys_kernel(5) ctrl-alt-del set one
/// switch, root's alone. The case sends no keystroke and restarts no system.
pub(super) fn ctrl_alt_del() -> CaseResult {
    let start = cad()?;
    let result = (|| -> Checked {
        let st = super::stat(CAD)?;
        want(st.st_mode == 0o100644 && st.st_uid == 0, format!("{CAD} has mode {:o}", st.st_mode))?;
        ok("CAD_ON", reboot(MAGIC2, CAD_ON))?;
        want(cad()? == "1\n", "CAD_ON reads back as 1")?;
        ok("CAD_OFF", reboot(MAGIC2B, CAD_OFF))?;
        want(cad()? == "0\n", "CAD_OFF reads back as 0")?;
        refused("a wrong second magic", reboot(1, CAD_ON), EINVAL)?;
        want(cad()? == "0\n", "a refused call changes nothing")?;
        ok("writing 1", write_text(CAD, "1\n"))?;
        want(cad()? == "1\n", "the file sets the switch")?;
        ok("writing 0", write_text(CAD, "0"))?;
        want(cad()? == "0\n", "the file clears the switch")
    })();
    let users = as_user(A, || {
        refused("CAD_ON as a user", reboot(MAGIC2, CAD_ON), EPERM)?;
        refused("opening the file for writing as a user", open(CAD, O_WRONLY, 0), EACCES)
    });
    let restored = write_text(CAD, &start);
    result?;
    users?;
    want(cad()? == start, "ctrl-alt-del restored")?;
    ok("restoring ctrl-alt-del", restored)?;
    Ok(())
}

fn read_adj(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("reading {path}: {e}"))
}

/// The number after `name` in a /proc file, in kB.
fn kilobytes(path: &str, name: &str) -> Result<u64, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let line = text.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':'));
    line.and_then(|rest| rest.trim().strip_suffix(" kB")?.parse().ok()).ok_or_else(|| format!("{path} has no {name}"))
}

/// Use `frames` times 64 KiB more of the stack, and tell its size from there.
#[inline(never)]
fn deep(frames: u32) -> Result<u64, String> {
    let room = std::hint::black_box([1u8; 65536]);
    let size = if frames == 0 { kilobytes("/proc/self/status", "VmStack") } else { deep(frames - 1) };
    std::hint::black_box(&room);
    size
}

/// Show the size of the first thread's stack before and after it grows.
pub(super) fn deep_stack_program() -> ! {
    println!("{:?} {:?}", kilobytes("/proc/self/status", "VmStack"), deep(16));
    std::process::exit(0)
}

/// Figures of proc_pid_status(5) and proc_meminfo(5) that follow what a process
/// does, and proc_pid_syscall(5).
pub(super) fn proc_figures() -> CaseResult {
    as_account(None, || {
        let status = "/proc/self/status";
        let (code, size) = (kilobytes(status, "VmCode")?, kilobytes(status, "VmSize")?);
        want(code >= 64 && code < size, format!("a text of {code} kB in a process of {size} kB"))?;
        // A case runs on a thread's stack, which is a mapping.
        let out = std::process::Command::new("/proc/self/exe").arg("--deep-stack").output();
        let shown = String::from_utf8_lossy(&out.map_err(|e| format!("a copy of the suite: {e}"))?.stdout).into_owned();
        let sizes: Vec<u64> = shown.split(|c: char| !c.is_ascii_digit()).filter_map(|size| size.parse().ok()).collect();
        want(sizes.len() == 2 && sizes[0] > 0 && sizes[1] >= 1024, format!("a stack that grew by 1 MiB shows {shown:?}"))?;

        // A byte in each 2 MiB takes a table of its own.
        const TABLES: usize = 256;
        const STEP: usize = 2 << 20;
        let before = kilobytes("/proc/meminfo", "PageTables")?;
        let at = ok("mmap", sc(nr::MMAP, &[0, (TABLES * STEP) as u64, 3, 0x22, u64::MAX, 0]))? as usize;
        for table in 0..TABLES {
            // SAFETY: the byte lies in the mapping just made.
            unsafe { ((at + table * STEP) as *mut u8).write_volatile(1) };
        }
        let after = kilobytes("/proc/meminfo", "PageTables")?;
        ok("munmap", sc(nr::MUNMAP, &[at as u64, (TABLES * STEP) as u64]))?;
        // Others may end meanwhile.
        want(after >= before + 4 * TABLES as u64 / 2, format!("{TABLES} more tables took PageTables from {before} to {after} kB"))?;

        // Two files of one folder have two inodes.
        ok("dup3", sc(nr::DUP3, &[0, 115, 0]))?;
        let inode = |name: &str| {
            let entry = std::fs::symlink_metadata(format!("/proc/self/{name}"));
            entry.map(|entry| std::os::unix::fs::MetadataExt::ino(&entry)).map_err(|e| format!("{name}: {e}"))
        };
        let (score, link) = (inode("oom_score")?, inode("fd/115")?);
        close(115);
        want(score != link, format!("oom_score and fd/115 are both inode {score}"))?;

        let child = Child::start()?;
        let path = format!("/proc/{}/syscall", child.pid);
        if !cfg!(target_arch = "aarch64") {
            return refused("a file for this processor", open(&path, O_RDONLY, 0), ENOENT);
        }
        let own = std::fs::read_to_string("/proc/self/syscall").map_err(|e| format!("own syscall: {e}"))?;
        want(own == "running\n", format!("the reader itself shows {own:?}"))?;
        let mut line = String::new();
        for _ in 0..200 {
            line = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
            if line != "running\n" {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let fields: Vec<&str> = line.split_whitespace().collect();
        let read = nr::READ.to_string();
        want(fields.len() == 9 && fields[0] == read && fields[3] == "0x1", format!("a read of one byte shows {line:?}"))?;
        become_account(A)?;
        refused("another user's", open(&path, O_RDONLY, 0), EACCES)
    })
}

/// proc_pid_oom_score_adj(5): read and written, inherited by fork, and a
/// privileged write sets a floor no unprivileged one goes below.
pub(super) fn oom_score_adj() -> CaseResult {
    as_account(None, || {
        let own = "/proc/self/oom_score_adj";
        want(read_adj(own)? == "0\n", "a process starts at 0")?;
        let st = super::stat(own)?;
        want(st.st_mode == 0o100644 && st.st_uid == 0, format!("mode {:o}, owner {}", st.st_mode, st.st_uid))?;
        want(write_text(own, "500") == 3 && read_adj(own)? == "500\n", "500 reads back")?;
        want(write_text(own, " 200\n") == 5 && read_adj(own)? == "200\n", "whitespace is allowed")?;
        for bad in ["1001", "-1001", "12x", "abc"] {
            refused(&format!("writing {bad:?}"), write_text(own, bad), EINVAL)?;
        }
        want(write_text(own, "+7") == 2 && read_adj(own)? == "7\n", "a sign is allowed")?;
        // The child reports what it reads through its exit status.
        let status = match process::fork().map_err(|e| format!("fork: {e:?}"))? {
            ForkResult::Child => process::exit(i32::from(read_adj(own).ok().as_deref() != Some("7\n"))),
            ForkResult::Parent(child) => wait(child.raw() as i32)?,
        };
        want(status == 0, "a forked child inherits the value")?;
        ok("root sets 250", write_text(own, "250"))?;
        become_account(A)?;
        // The change of user leaves the process not dumpable, and its files root's.
        refused("a user opening the file after the change of user", open(own, O_WRONLY, 0), EACCES)?;
        ok("PR_SET_DUMPABLE", sc(nr::PRCTL, &[PR_SET_DUMPABLE, 1]))?;
        ok("a user raises to 300", write_text(own, "300"))?;
        ok("a user lowers back to 250", write_text(own, "250"))?;
        refused("a user below the floor root set", write_text(own, "100"), EACCES)?;
        want(read_adj(own)? == "250\n", "the refused write changed nothing")?;
        refused("a user opening root's for writing", open("/proc/1/oom_score_adj", O_WRONLY, 0), EACCES)
    })
}
