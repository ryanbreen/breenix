//! What the cases of `user_ns_cases` and `pid_ns_cases` share: raw calls, children, and the text that they write.
//!
//! Each case makes its calls with the kernel's own arguments and writes a line for what each gave. The text never has a
//! process ID of the machine, an inode number, or a time: the case compares those itself, and writes whether they were
//! right. So Linux and Breenix can be asked with one program, and give one text. The calls' numbers and constants are
//! those of the rust-lang libc crate.
use std::ffi::CString;

pub type Case = (&'static str, Who, fn());

/// Whom a case runs as: user 0, user 1000 of group 1000 with group 10 beside it, or both in turn.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Root,
    User,
    Both,
}

#[cfg(target_arch = "aarch64")]
pub mod nr {
    pub const SETXATTR: u64 = 5;
    pub const FSETXATTR: u64 = 7;
    pub const REMOVEXATTR: u64 = 14;
    pub const FREMOVEXATTR: u64 = 16;
    pub const DUP3: u64 = 24;
    pub const FCNTL: u64 = 25;
    pub const IOCTL: u64 = 29;
    pub const IOPRIO_SET: u64 = 30;
    pub const IOPRIO_GET: u64 = 31;
    pub const MKNODAT: u64 = 33;
    pub const UMOUNT2: u64 = 39;
    pub const MOUNT: u64 = 40;
    pub const PIVOT_ROOT: u64 = 41;
    pub const FCHDIR: u64 = 50;
    pub const CHROOT: u64 = 51;
    pub const FCHMOD: u64 = 52;
    pub const FCHMODAT: u64 = 53;
    pub const FCHOWNAT: u64 = 54;
    pub const FCHOWN: u64 = 55;
    pub const OPENAT: u64 = 56;
    pub const CLOSE: u64 = 57;
    pub const PIPE2: u64 = 59;
    pub const READ: u64 = 63;
    pub const WRITE: u64 = 64;
    pub const PREAD: u64 = 67;
    pub const PWRITE: u64 = 68;
    pub const PPOLL: u64 = 73;
    pub const READLINKAT: u64 = 78;
    pub const UTIMENSAT: u64 = 88;
    pub const EXIT_GROUP: u64 = 94;
    pub const WAITID: u64 = 95;
    pub const UNSHARE: u64 = 97;
    pub const NANOSLEEP: u64 = 101;
    pub const PTRACE: u64 = 117;
    pub const SCHED_SETSCHEDULER: u64 = 119;
    pub const SCHED_GETSCHEDULER: u64 = 120;
    pub const KILL: u64 = 129;
    pub const TKILL: u64 = 130;
    pub const TGKILL: u64 = 131;
    pub const RT_SIGACTION: u64 = 134;
    pub const RT_SIGPROCMASK: u64 = 135;
    pub const RT_SIGTIMEDWAIT: u64 = 137;
    pub const RT_SIGQUEUEINFO: u64 = 138;
    pub const SETPRIORITY: u64 = 140;
    pub const GETPRIORITY: u64 = 141;
    pub const REBOOT: u64 = 142;
    pub const SETGID: u64 = 144;
    pub const SETUID: u64 = 146;
    pub const SETRESUID: u64 = 147;
    pub const GETRESUID: u64 = 148;
    pub const SETRESGID: u64 = 149;
    pub const GETRESGID: u64 = 150;
    pub const SETFSUID: u64 = 151;
    pub const SETPGID: u64 = 154;
    pub const GETPGID: u64 = 155;
    pub const GETSID: u64 = 156;
    pub const SETSID: u64 = 157;
    pub const GETGROUPS: u64 = 158;
    pub const SETGROUPS: u64 = 159;
    pub const SETHOSTNAME: u64 = 161;
    pub const PRCTL: u64 = 167;
    pub const CLOCK_SETTIME: u64 = 112;
    pub const CLOCK_GETTIME: u64 = 113;
    pub const GETPID: u64 = 172;
    pub const GETPPID: u64 = 173;
    pub const GETTID: u64 = 178;
    pub const MSGGET: u64 = 186;
    pub const MSGCTL: u64 = 187;
    pub const MSGSND: u64 = 189;
    pub const SEMGET: u64 = 190;
    pub const SEMCTL: u64 = 191;
    pub const SHMGET: u64 = 194;
    pub const SHMCTL: u64 = 195;
    pub const SHMAT: u64 = 196;
    pub const SOCKET: u64 = 198;
    pub const SOCKETPAIR: u64 = 199;
    pub const BIND: u64 = 200;
    pub const LISTEN: u64 = 201;
    pub const ACCEPT: u64 = 202;
    pub const CONNECT: u64 = 203;
    pub const GETSOCKNAME: u64 = 204;
    pub const SETSOCKOPT: u64 = 208;
    pub const GETSOCKOPT: u64 = 209;
    pub const SENDMSG: u64 = 211;
    pub const RECVMSG: u64 = 212;
    pub const CLONE: u64 = 220;
    pub const EXECVE: u64 = 221;
    pub const SWAPON: u64 = 224;
    pub const WAIT4: u64 = 260;
    pub const PRLIMIT64: u64 = 261;
    pub const SETNS: u64 = 268;
    pub const SCHED_GETAFFINITY: u64 = 123;
    pub const CAPGET: u64 = 90;
    pub const CAPSET: u64 = 91;
}
#[cfg(target_arch = "x86_64")]
pub mod nr {
    pub const READ: u64 = 0;
    pub const WRITE: u64 = 1;
    pub const CLOSE: u64 = 3;
    pub const RT_SIGACTION: u64 = 13;
    pub const RT_SIGPROCMASK: u64 = 14;
    pub const IOCTL: u64 = 16;
    pub const PREAD: u64 = 17;
    pub const PWRITE: u64 = 18;
    pub const SHMGET: u64 = 29;
    pub const SHMAT: u64 = 30;
    pub const SHMCTL: u64 = 31;
    pub const NANOSLEEP: u64 = 35;
    pub const GETPID: u64 = 39;
    pub const SOCKET: u64 = 41;
    pub const CONNECT: u64 = 42;
    pub const ACCEPT: u64 = 43;
    pub const SENDMSG: u64 = 46;
    pub const RECVMSG: u64 = 47;
    pub const BIND: u64 = 49;
    pub const LISTEN: u64 = 50;
    pub const GETSOCKNAME: u64 = 51;
    pub const SOCKETPAIR: u64 = 53;
    pub const SETSOCKOPT: u64 = 54;
    pub const GETSOCKOPT: u64 = 55;
    pub const CLONE: u64 = 56;
    pub const EXECVE: u64 = 59;
    pub const WAIT4: u64 = 61;
    pub const KILL: u64 = 62;
    pub const SEMGET: u64 = 64;
    pub const SEMCTL: u64 = 66;
    pub const MSGGET: u64 = 68;
    pub const MSGSND: u64 = 69;
    pub const MSGCTL: u64 = 71;
    pub const FCNTL: u64 = 72;
    pub const FCHMOD: u64 = 91;
    pub const FCHOWN: u64 = 93;
    pub const PTRACE: u64 = 101;
    pub const SETUID: u64 = 105;
    pub const SETGID: u64 = 106;
    pub const SETPGID: u64 = 109;
    pub const GETPPID: u64 = 110;
    pub const SETSID: u64 = 112;
    pub const GETGROUPS: u64 = 115;
    pub const SETGROUPS: u64 = 116;
    pub const SETRESUID: u64 = 117;
    pub const GETRESUID: u64 = 118;
    pub const SETRESGID: u64 = 119;
    pub const GETRESGID: u64 = 120;
    pub const GETPGID: u64 = 121;
    pub const SETFSUID: u64 = 122;
    pub const GETSID: u64 = 124;
    pub const CAPGET: u64 = 125;
    pub const CAPSET: u64 = 126;
    pub const RT_SIGTIMEDWAIT: u64 = 128;
    pub const RT_SIGQUEUEINFO: u64 = 129;
    pub const GETPRIORITY: u64 = 140;
    pub const SETPRIORITY: u64 = 141;
    pub const SCHED_SETSCHEDULER: u64 = 144;
    pub const SCHED_GETSCHEDULER: u64 = 145;
    pub const PRCTL: u64 = 157;
    pub const CHROOT: u64 = 161;
    pub const CLOCK_SETTIME: u64 = 227;
    pub const CLOCK_GETTIME: u64 = 228;
    pub const FCHDIR: u64 = 81;
    pub const PIVOT_ROOT: u64 = 155;
    pub const MOUNT: u64 = 165;
    pub const UMOUNT2: u64 = 166;
    pub const SWAPON: u64 = 167;
    pub const REBOOT: u64 = 169;
    pub const SETHOSTNAME: u64 = 170;
    pub const GETTID: u64 = 186;
    pub const SETXATTR: u64 = 188;
    pub const FSETXATTR: u64 = 190;
    pub const REMOVEXATTR: u64 = 197;
    pub const FREMOVEXATTR: u64 = 199;
    pub const TKILL: u64 = 200;
    pub const SCHED_GETAFFINITY: u64 = 204;
    pub const EXIT_GROUP: u64 = 231;
    pub const TGKILL: u64 = 234;
    pub const WAITID: u64 = 247;
    pub const IOPRIO_SET: u64 = 251;
    pub const IOPRIO_GET: u64 = 252;
    pub const OPENAT: u64 = 257;
    pub const MKNODAT: u64 = 259;
    pub const FCHOWNAT: u64 = 260;
    pub const READLINKAT: u64 = 267;
    pub const PPOLL: u64 = 271;
    pub const FCHMODAT: u64 = 268;
    pub const UNSHARE: u64 = 272;
    pub const UTIMENSAT: u64 = 280;
    pub const DUP3: u64 = 292;
    pub const PIPE2: u64 = 293;
    pub const PRLIMIT64: u64 = 302;
    pub const SETNS: u64 = 308;
}
/// These have one number on both.
pub const PIDFD_SEND_SIGNAL: u64 = 424;
pub const PIDFD_OPEN: u64 = 434;
pub const CLONE3: u64 = 435;
pub const FCHMODAT2: u64 = 452;

pub const CLONE_VM: u64 = 0x100;
pub const CLONE_FS: u64 = 0x200;
pub const CLONE_SIGHAND: u64 = 0x800;
pub const CLONE_PIDFD: u64 = 0x1000;
pub const CLONE_PARENT: u64 = 0x8000;
pub const CLONE_THREAD: u64 = 0x1_0000;
pub const CLONE_PARENT_SETTID: u64 = 0x10_0000;
pub const CLONE_CHILD_SETTID: u64 = 0x100_0000;
pub const NEWNS: u64 = 0x2_0000;
pub const NEWUTS: u64 = 0x400_0000;
pub const NEWIPC: u64 = 0x800_0000;
pub const NEWUSER: u64 = 0x1000_0000;
pub const NEWPID: u64 = 0x2000_0000;
pub const SIGKILL: u64 = 9;
pub const SIGUSR1: u64 = 10;
pub const SIGTERM: u64 = 15;
pub const SIGCHLD: u64 = 17;
pub const SIGSTOP: u64 = 19;
pub const AT_FDCWD: u64 = (-100i64) as u64;
pub const O_RDONLY: u64 = 0;
pub const O_WRONLY: u64 = 1;
pub const O_RDWR: u64 = 2;
pub const O_CREAT: u64 = 0o100;

#[cfg(target_arch = "aarch64")]
pub fn sc(number: u64, a: &[u64]) -> i64 {
    let at = |i: usize| a.get(i).copied().unwrap_or(0);
    let result;
    // SAFETY: each caller gives the call valid addresses, or wants its error.
    unsafe {
        core::arch::asm!("svc #0", in("x8") number, inlateout("x0") at(0) => result, in("x1") at(1), in("x2") at(2),
            in("x3") at(3), in("x4") at(4), in("x5") at(5), options(nostack));
    }
    result
}
#[cfg(target_arch = "x86_64")]
pub fn sc(number: u64, a: &[u64]) -> i64 {
    let at = |i: usize| a.get(i).copied().unwrap_or(0);
    let result;
    // SAFETY: each caller gives the call valid addresses, or wants its error.
    unsafe {
        core::arch::asm!("syscall", inlateout("rax") number as i64 => result, in("rdi") at(0), in("rsi") at(1),
            in("rdx") at(2), in("r10") at(3), in("r8") at(4), in("r9") at(5), lateout("rcx") _, lateout("r11") _,
            options(nostack));
    }
    result
}

/// The answer of a call: its number, or the name of its error.
pub fn r(value: i64) -> String {
    const NAMES: &[(i64, &str)] = &[
        (1, "EPERM"), (2, "ENOENT"), (3, "ESRCH"), (5, "EIO"), (9, "EBADF"), (10, "ECHILD"), (11, "EAGAIN"), (12, "ENOMEM"),
        (13, "EACCES"), (14, "EFAULT"), (16, "EBUSY"), (17, "EEXIST"), (19, "ENODEV"), (20, "ENOTDIR"), (21, "EISDIR"),
        (22, "EINVAL"), (25, "ENOTTY"), (28, "ENOSPC"), (30, "EROFS"), (34, "ERANGE"), (38, "ENOSYS"), (75, "EOVERFLOW"),
        (87, "EUSERS"), (95, "EOPNOTSUPP"),
    ];
    if (-4095..0).contains(&value) {
        return NAMES.iter().find(|(errno, _)| *errno == -value).map_or(format!("errno {}", -value), |(_, n)| n.to_string());
    }
    value.to_string()
}

/// `ok` for a call that worked, whatever it gave, else the error's name.
pub fn ok(value: i64) -> String {
    if value >= 0 { "ok".into() } else { r(value) }
}

/// Write a line of the case's text, in one write. A case's descriptor 1 leads to `text`.
pub fn line(text: String) {
    let text = format!("{text}\n");
    sc(nr::WRITE, &[1, text.as_ptr() as u64, text.len() as u64]);
}

macro_rules! say {
    ($($arg:tt)*) => { line(format!($($arg)*)) };
}
pub(crate) use say;

pub fn c(text: &str) -> CString {
    CString::new(text).unwrap()
}

pub fn close(fd: i64) {
    sc(nr::CLOSE, &[fd as u64]);
}

pub fn open(path: &str, flags: u64) -> i64 {
    sc(nr::OPENAT, &[AT_FDCWD, c(path).as_ptr() as u64, flags, 0o644])
}

pub fn exit(status: i32) -> ! {
    loop {
        sc(nr::EXIT_GROUP, &[status as u64]);
    }
}

/// clone(2) with `flags`, which name the end's signal too, for a child on a copy of the memory.
pub fn fork_with(flags: u64) -> i64 {
    sc(nr::CLONE, &[flags, 0, 0, 0, 0])
}

/// A child of `flags` that runs `f` and ends with its answer, or the error's number.
pub fn child_with(flags: u64, f: impl FnOnce() -> i32) -> i64 {
    match fork_with(flags) {
        0 => exit(f()),
        pid => pid,
    }
}

pub fn child(f: impl FnOnce() -> i32) -> i64 {
    child_with(SIGCHLD, f)
}

/// Wait for `pid`: how it ended.
pub fn wait(pid: i64) -> String {
    if pid < 0 {
        return format!("no child: {}", r(pid));
    }
    let mut status = 0i32;
    let got = sc(nr::WAIT4, &[pid as u64, &raw mut status as u64, 0, 0]);
    if got != pid {
        return format!("wait {}", r(got));
    }
    ended(status)
}

pub fn ended(status: i32) -> String {
    match status & 0x7f {
        0 => format!("exited {}", status >> 8 & 0xff),
        0x7f => format!("stopped by {}", status >> 8 & 0xff),
        signal => format!("killed by {signal}"),
    }
}

/// A pipe for one word at a time between a case and its child.
pub struct Pipe([i32; 2]);

impl Pipe {
    pub fn new() -> Self {
        let mut ends = [0i32; 2];
        sc(nr::PIPE2, &[ends.as_mut_ptr() as u64, 0]);
        Self(ends)
    }
    pub fn put(&self, word: i64) {
        sc(nr::WRITE, &[self.0[1] as u64, &raw const word as u64, 8]);
    }
    /// The next word. It is i64::MIN when every writer has gone.
    pub fn get(&self) -> i64 {
        let mut word = i64::MIN;
        sc(nr::READ, &[self.0[0] as u64, &raw mut word as u64, 8]);
        word
    }
    /// Give this process's writing end up.
    pub fn only_read(&self) {
        close(self.0[1].into());
    }
}

/// Start a thread that sleeps. A fork may come next: it has let go of what a start holds.
pub fn second_thread() {
    let started = std::sync::Arc::new(Pipe::new());
    let thread = started.clone();
    std::mem::forget(std::thread::spawn(move || {
        thread.put(0);
        sleep_ms(20_000);
    }));
    started.get();
}

/// Everything in the file at `path`, or the error's name.
pub fn read(path: &str) -> String {
    match std::fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(error) => error.raw_os_error().map_or("no errno".into(), |errno| r(-i64::from(errno))),
    }
}

/// One write(2) of `text` to the file at `path`: how it went.
pub fn write(path: &str, text: &str) -> String {
    let fd = open(path, O_WRONLY);
    if fd < 0 {
        return format!("open {}", r(fd));
    }
    let wrote = sc(nr::WRITE, &[fd as u64, text.as_ptr() as u64, text.len() as u64]);
    close(fd);
    if wrote == text.len() as i64 { "ok".into() } else { r(wrote) }
}

/// Where the link at `path` leads, or the error's name.
pub fn link(path: &str) -> String {
    let mut text = [0u8; 256];
    let len = sc(nr::READLINKAT, &[AT_FDCWD, c(path).as_ptr() as u64, text.as_mut_ptr() as u64, 256]);
    if len < 0 { r(len) } else { String::from_utf8_lossy(&text[..len as usize]).into_owned() }
}

/// The fields of the lines of /proc/`who`/status that `names` lists, on one line, with one space between.
pub fn status(who: &str, names: &[&str]) -> String {
    let text = read(&format!("/proc/{who}/status"));
    let found: Vec<String> = names
        .iter()
        .map(|name| {
            let line = text.lines().find_map(|line| line.strip_prefix(name).and_then(|rest| rest.strip_prefix(':')));
            format!("{name} {}", line.map_or("none".into(), |line| line.split_whitespace().collect::<Vec<_>>().join(" ")))
        })
        .collect();
    found.join(", ")
}

pub fn unshare(flags: u64) -> i64 {
    sc(nr::UNSHARE, &[flags])
}

/// The real, effective, and saved ID that getresuid or getresgid gives.
pub fn three(call: u64) -> [u32; 3] {
    let mut ids = [0u32; 3];
    let at = ids.as_mut_ptr() as u64;
    sc(call, &[at, at + 4, at + 8]);
    ids
}

pub fn ids() -> String {
    format!("uid {:?} gid {:?}", three(nr::GETRESUID), three(nr::GETRESGID))
}

pub fn groups() -> String {
    let mut list = [0u32; 32];
    let n = sc(nr::GETGROUPS, &[32, list.as_mut_ptr() as u64]);
    if n < 0 { r(n) } else { format!("{:?}", &list[..n as usize]) }
}

pub fn getpid() -> i64 {
    sc(nr::GETPID, &[])
}

/// Become user `uid` and group `gid` with `groups` beside it, and be open to inspection, as a program that this
/// user started is.
pub fn become_user(uid: u32, gid: u32, groups: &[u32]) -> i64 {
    let failed = sc(nr::SETGROUPS, &[groups.len() as u64, groups.as_ptr() as u64])
        | sc(nr::SETRESGID, &[gid.into(); 3])
        | sc(nr::SETRESUID, &[uid.into(); 3]);
    failed | sc(nr::PRCTL, &[4, 1]) // PR_SET_DUMPABLE
}

pub fn sleep_ms(ms: u64) {
    let time = [ms / 1000, ms % 1000 * 1_000_000];
    sc(nr::NANOSLEEP, &[time.as_ptr() as u64, 0]);
}

/// The text of the cases that `only` names, or of all of them, which run one after another.
pub fn text(cases: &[Case], only: Option<&str>) -> String {
    let mut all = String::new();
    for &(name, who, case) in cases.iter().filter(|(name, ..)| only.is_none_or(|only| only == *name)) {
        all.push_str(&format!("== {name}\n"));
        for user in [false, true] {
            if who == Who::Both || (who == Who::User) == user {
                if who == Who::Both {
                    all.push_str(if user { "-- user\n" } else { "-- root\n" });
                }
                all.push_str(&run(case, user));
            }
        }
    }
    all
}

/// The text of one case, which runs in a child of its own.
fn run(case: fn(), user: bool) -> String {
    let mut ends = [0i32; 2];
    sc(nr::PIPE2, &[ends.as_mut_ptr() as u64, 0]);
    let pid = child(|| {
        close(ends[0].into());
        sc(nr::DUP3, &[ends[1] as u64, 1, 0]);
        close(ends[1].into());
        // What the runner has need not be what the cases ask for: a service or PID 1 may ignore SIGHUP, SIGINT, and
        // SIGQUIT, and has no supplementary group, where a login of root has group 0.
        for signal in 1..=3 {
            let default = [0u64; 4];
            sc(nr::RT_SIGACTION, &[signal, default.as_ptr() as u64, 0, 8]);
        }
        if !user {
            sc(nr::SETGROUPS, &[1, [0u32].as_ptr() as u64]);
        }
        if user && become_user(1000, 1000, &[10, 1000]) != 0 {
            line("cannot become user 1000".into());
            return 1;
        }
        case();
        0
    });
    close(ends[1].into());
    let mut text = Vec::new();
    loop {
        let mut part = [0u8; 4096];
        match sc(nr::READ, &[ends[0] as u64, part.as_mut_ptr() as u64, 4096]) {
            n @ 1.. => text.extend_from_slice(&part[..n as usize]),
            -4 => {}
            _ => break,
        }
    }
    close(ends[0].into());
    let end = wait(pid);
    let mut text = String::from_utf8_lossy(&text).into_owned();
    if end != "exited 0" {
        text.push_str(&format!("the case: {end}\n"));
    }
    text
}
