//! What a tracer sees of small programs through ptrace(2), as text.
//!
//! Each function runs a program that makes a few system calls of its own, follows it, and
//! writes down each stop. `ptrace_cases.txt` holds what Linux answered to the same code,
//! so a case passes when Breenix gives the same text (`suite_ptrace`). Nothing here names a
//! process ID, a time, or an address: they are compared here, and the text says whether they
//! were right.
//!
//! The requests, options, and layouts are those of ptrace(2), wait(2), process_vm_readv(2),
//! and seccomp(2), with the numbers of the rust-lang libc crate.
use std::fmt::Write as _;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};

pub type Case = (&'static str, fn() -> String);

pub const CASES: &[Case] = &[
    ("calls", calls),
    ("traceme-exec", traceme_exec),
    ("children", children),
    ("signals", signals),
    ("restarts", restarts),
    ("group-stop", group_stop),
    ("change-call", change_call),
    ("filter", filter),
    ("memory", memory),
    ("requests", requests),
    ("waits", waits),
    ("tracer-threads", tracer_threads),
    ("exec-takes-number", exec_takes_number),
    ("tracer-thread-ends", tracer_thread_ends),
    ("attach-stopped", attach_stopped),
    ("leave", leave),
    ("tracer-ends", tracer_ends),
    ("killed", killed),
    ("exec-in-thread", exec_in_thread),
    ("status", status),
    ("who-may", who_may),
    ("set-user-id", set_user_id),
];

#[cfg(target_arch = "aarch64")]
mod nr {
    pub const UNLINKAT: u64 = 35;
    pub const FCHMODAT: u64 = 53;
    pub const PIPE2: u64 = 59;
    pub const CLOSE: u64 = 57;
    pub const READ: u64 = 63;
    pub const WRITE: u64 = 64;
    pub const PSELECT6: u64 = 72;
    pub const PPOLL: u64 = 73;
    pub const EXIT: u64 = 93;
    pub const EXIT_GROUP: u64 = 94;
    pub const WAITID: u64 = 95;
    pub const FUTEX: u64 = 98;
    pub const NANOSLEEP: u64 = 101;
    pub const CLOCK_NANOSLEEP: u64 = 115;
    pub const PTRACE: u64 = 117;
    pub const RESTART_SYSCALL: u64 = 128;
    pub const KILL: u64 = 129;
    pub const TGKILL: u64 = 131;
    pub const SIGSUSPEND: u64 = 133;
    pub const SIGACTION: u64 = 134;
    pub const SIGPROCMASK: u64 = 135;
    pub const SIGTIMEDWAIT: u64 = 137;
    pub const SIGRETURN: u64 = 139;
    pub const SETRESGID: u64 = 149;
    pub const SETRESUID: u64 = 147;
    pub const SETGROUPS: u64 = 159;
    pub const SETPGID: u64 = 154;
    pub const PRCTL: u64 = 167;
    pub const GETPID: u64 = 172;
    pub const GETPPID: u64 = 173;
    pub const GETUID: u64 = 174;
    pub const GETEUID: u64 = 175;
    pub const GETTID: u64 = 178;
    pub const CLONE: u64 = 220;
    pub const EXECVE: u64 = 221;
    pub const MMAP: u64 = 222;
    pub const WAIT4: u64 = 260;
    pub const PROCESS_VM_READV: u64 = 270;
    pub const PROCESS_VM_WRITEV: u64 = 271;
    pub const SECCOMP: u64 = 277;
    pub const EPOLL_PWAIT: u64 = 22;
    pub const EPOLL_CREATE1: u64 = 20;
}
#[cfg(target_arch = "x86_64")]
mod nr {
    pub const UNLINKAT: u64 = 263;
    pub const FCHMODAT: u64 = 268;
    pub const PIPE2: u64 = 293;
    pub const CLOSE: u64 = 3;
    pub const READ: u64 = 0;
    pub const WRITE: u64 = 1;
    pub const PSELECT6: u64 = 270;
    pub const PPOLL: u64 = 271;
    pub const EXIT: u64 = 60;
    pub const EXIT_GROUP: u64 = 231;
    pub const WAITID: u64 = 247;
    pub const FUTEX: u64 = 202;
    pub const NANOSLEEP: u64 = 35;
    pub const CLOCK_NANOSLEEP: u64 = 230;
    pub const PTRACE: u64 = 101;
    pub const RESTART_SYSCALL: u64 = 219;
    pub const KILL: u64 = 62;
    pub const TGKILL: u64 = 234;
    pub const SIGSUSPEND: u64 = 130;
    pub const SIGACTION: u64 = 13;
    pub const SIGPROCMASK: u64 = 14;
    pub const SIGTIMEDWAIT: u64 = 128;
    pub const SIGRETURN: u64 = 15;
    pub const SETRESGID: u64 = 119;
    pub const SETRESUID: u64 = 117;
    pub const SETGROUPS: u64 = 116;
    pub const SETPGID: u64 = 109;
    pub const PRCTL: u64 = 157;
    pub const GETPID: u64 = 39;
    pub const GETPPID: u64 = 110;
    pub const GETUID: u64 = 102;
    pub const GETEUID: u64 = 107;
    pub const GETTID: u64 = 186;
    pub const CLONE: u64 = 56;
    pub const EXECVE: u64 = 59;
    pub const MMAP: u64 = 9;
    pub const WAIT4: u64 = 61;
    pub const PROCESS_VM_READV: u64 = 310;
    pub const PROCESS_VM_WRITEV: u64 = 311;
    pub const SECCOMP: u64 = 317;
    pub const EPOLL_PWAIT: u64 = 281;
    pub const EPOLL_CREATE1: u64 = 291;
}

/// The names of the calls that the programs here make.
const NAMES: &[(u64, &str)] = &[
    (nr::CLOSE, "close"), (nr::READ, "read"), (nr::WRITE, "write"),
    (nr::PSELECT6, "pselect6"), (nr::PPOLL, "ppoll"), (nr::EXIT, "exit"), (nr::EXIT_GROUP, "exit_group"),
    (nr::FUTEX, "futex"), (nr::NANOSLEEP, "nanosleep"), (nr::CLOCK_NANOSLEEP, "clock_nanosleep"),
    (nr::PTRACE, "ptrace"), (nr::RESTART_SYSCALL, "restart_syscall"), (nr::KILL, "kill"), (nr::TGKILL, "tgkill"),
    (nr::SIGSUSPEND, "rt_sigsuspend"), (nr::SIGACTION, "rt_sigaction"), (nr::SIGPROCMASK, "rt_sigprocmask"),
    (nr::SIGTIMEDWAIT, "rt_sigtimedwait"), (nr::SIGRETURN, "rt_sigreturn"), (nr::GETPID, "getpid"),
    (nr::GETPPID, "getppid"), (nr::GETUID, "getuid"), (nr::GETEUID, "geteuid"), (nr::GETTID, "gettid"),
    (nr::CLONE, "clone"), (nr::EXECVE, "execve"), (nr::WAIT4, "wait4"), (nr::PRCTL, "prctl"),
    (nr::EPOLL_PWAIT, "epoll_pwait"), (nr::SETPGID, "setpgid"), (nr::SECCOMP, "seccomp"),
];
fn name(number: u64) -> String {
    let known = NAMES.iter().find(|(known, _)| *known == number);
    known.map_or_else(|| format!("call {}", number as i64), |(_, name)| (*name).into())
}

/// One system call.
#[cfg(target_arch = "aarch64")]
fn sc(number: u64, a: &[u64]) -> i64 {
    let at = |i: usize| a.get(i).copied().unwrap_or(0);
    let result;
    // SAFETY: each caller gives the call valid addresses, or wants its error.
    unsafe {
        core::arch::asm!("svc #0", in("x8") number, inlateout("x0") at(0) => result, in("x1") at(1),
            in("x2") at(2), in("x3") at(3), in("x4") at(4), in("x5") at(5), options(nostack));
    }
    result
}
#[cfg(target_arch = "x86_64")]
fn sc(number: u64, a: &[u64]) -> i64 {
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

const TRACEME: u64 = 0;
const PEEKDATA: u64 = 2;
const POKEDATA: u64 = 5;
const CONT: u64 = 7;
const KILL: u64 = 8;
const SINGLESTEP: u64 = 9;
const GETREGS: u64 = 12;
const ATTACH: u64 = 16;
const DETACH: u64 = 17;
const SYSCALL: u64 = 24;
const SETOPTIONS: u64 = 0x4200;
const GETEVENTMSG: u64 = 0x4201;
const GETSIGINFO: u64 = 0x4202;
const SETSIGINFO: u64 = 0x4203;
const GETREGSET: u64 = 0x4204;
const SETREGSET: u64 = 0x4205;
const SEIZE: u64 = 0x4206;
const INTERRUPT: u64 = 0x4207;
const LISTEN: u64 = 0x4208;
const GETSIGMASK: u64 = 0x420a;
const SETSIGMASK: u64 = 0x420b;
const GET_SYSCALL_INFO: u64 = 0x420e;

const O_SYSGOOD: u64 = 1;
const O_FORK: u64 = 2;
const O_VFORK: u64 = 4;
const O_CLONE: u64 = 8;
const O_EXEC: u64 = 0x10;
const O_VFORKDONE: u64 = 0x20;
const O_EXIT: u64 = 0x40;
const O_SECCOMP: u64 = 0x80;
const O_EXITKILL: u64 = 0x10_0000;

const EVENT_STOP: i32 = 128;
const WALL: u64 = 0x4000_0000;
const WNOHANG: u64 = 1;
const WUNTRACED: u64 = 2;
const WNOTHREAD: u64 = 0x2000_0000;

const SIGHUP: i32 = 1;
const SIGKILL: i32 = 9;
const SIGUSR1: i32 = 10;
const SIGSEGV: i32 = 11;
const SIGUSR2: i32 = 12;
const SIGTERM: i32 = 15;
const SIGCHLD: i32 = 17;
const SIGCONT: i32 = 18;
const SIGSTOP: i32 = 19;
const SIGTRAP: i32 = 5;
const SIGTSTP: i32 = 20;

fn errno(result: i64) -> String {
    let name = match -result {
        1 => "EPERM", 3 => "ESRCH", 4 => "EINTR", 5 => "EIO", 9 => "EBADF", 10 => "ECHILD", 13 => "EACCES", 14 => "EFAULT",
        22 => "EINVAL", 38 => "ENOSYS", 110 => "ETIMEDOUT", 512 => "ERESTARTSYS", 513 => "ERESTARTNOINTR", 514 => "ERESTARTNOHAND",
        516 => "ERESTART_RESTARTBLOCK", 0..=i64::MAX => return if -result == 0 { "0".into() } else { format!("error {}", -result) },
        _ => return "ok".into(),
    };
    name.into()
}

/// The result of a request that gives nothing.
fn plain(result: i64) -> String { if result == 0 { "0".into() } else { errno(result) } }

fn pt(request: u64, pid: i32, address: u64, data: u64) -> i64 { sc(nr::PTRACE, &[request, pid as u64, address, data]) }
fn pipe() -> (u64, u64) {
    let mut fds = [0i32; 2];
    assert_eq!(sc(nr::PIPE2, &[fds.as_mut_ptr() as u64, 0]), 0, "pipe");
    (fds[0] as u64, fds[1] as u64)
}
fn getpid() -> i32 { sc(nr::GETPID, &[]) as i32 }
fn kill(pid: i32, signal: i32) -> i64 { sc(nr::KILL, &[pid as u64, signal as u64]) }
fn exit(code: u64) -> ! {
    sc(nr::EXIT_GROUP, &[code]);
    unreachable!()
}
fn sleep_ms(ms: u64) {
    let time = [ms / 1000, ms % 1000 * 1_000_000];
    sc(nr::NANOSLEEP, &[time.as_ptr() as u64, 0]);
}
/// A child that runs `body` and then exits with 0. The kernel ends it with this process.
fn child(body: impl FnOnce()) -> i32 {
    match sc(nr::CLONE, &[SIGCHLD as u64, 0, 0, 0, 0]) {
        0 => {
            body();
            exit(0)
        }
        pid => {
            assert!(pid > 0, "clone: {pid}");
            pid as i32
        }
    }
}
fn wait_as(pid: i32, options: u64) -> (i64, i32) {
    let mut status = 0i32;
    (sc(nr::WAIT4, &[pid as u64, &raw mut status as u64, options, 0]), status)
}
fn wait(pid: i32) -> i32 {
    let (got, status) = wait_as(pid, WALL);
    assert_eq!(got, i64::from(pid), "wait4 of {pid}");
    status
}
fn stopped(status: i32) -> bool { status & 0xff == 0x7f }

fn signal(number: i32) -> String {
    let name = match number {
        0 => "no signal", SIGHUP => "HUP", SIGTRAP => "TRAP", 0x85 => "TRAP|80", SIGKILL => "KILL", SIGUSR1 => "USR1",
        SIGSEGV => "SEGV", SIGUSR2 => "USR2", SIGTERM => "TERM", SIGCHLD => "CHLD", SIGCONT => "CONT",
        SIGSTOP => "STOP", SIGTSTP => "TSTP", 31 => "SYS",
        other => return format!("signal {other}"),
    };
    name.into()
}
fn status_text(status: i32) -> String {
    if stopped(status) {
        let event = match status >> 16 {
            0 => "", 1 => " fork", 2 => " vfork", 3 => " clone", 4 => " exec", 5 => " vfork-done", 6 => " exit",
            7 => " seccomp", EVENT_STOP => " event-stop",
            _ => " unknown event",
        };
        format!("stop {}{event}", signal(status >> 8 & 0xff))
    } else if status == 0xffff {
        "continued".into()
    } else if status & 0x7f == 0 {
        format!("exited {}", status >> 8)
    } else {
        format!("killed {}", signal(status & 0x7f))
    }
}

/// struct ptrace_syscall_info, in words, and what the request returned.
fn info(pid: i32) -> (i64, [u64; 11]) {
    let mut words = [0u64; 11];
    (pt(GET_SYSCALL_INFO, pid, 88, words.as_mut_ptr() as u64), words)
}
fn info_text(pid: i32) -> String {
    let (size, words) = info(pid);
    if size < 0 { return format!("info {}", errno(size)); }
    match words[0] as u8 {
        0 => format!("info none ({size})"),
        1 => format!("enter {} ({size})", name(words[3])),
        2 => {
            let (result, failed) = (words[3] as i64, words[4] as u8);
            format!("leave {} failed {failed} ({size})", if result < 0 { errno(result) } else { "ok".into() })
        }
        3 => format!("filter {} data {} ({size})", name(words[3]), words[10] as u32),
        op => format!("info {op}"),
    }
}
fn siginfo(pid: i32) -> (i64, [i32; 32]) {
    let mut words = [0i32; 32];
    (pt(GETSIGINFO, pid, 0, words.as_mut_ptr() as u64), words)
}
fn siginfo_text(pid: i32) -> String {
    let (result, words) = siginfo(pid);
    if result < 0 { return format!("siginfo {}", errno(result)); }
    let from = if words[4] == pid { " self" } else if words[4] == getpid() { " tracer" } else { "" };
    format!("siginfo {} code {:#x}{from}", signal(words[0]), words[2])
}
fn message(pid: i32) -> i64 {
    let mut word = 0u64;
    match pt(GETEVENTMSG, pid, 0, &raw mut word as u64) {
        0 => word as i64,
        error => error,
    }
}

/// Seize a child that waits for a byte on `gate`, with `options`, stop it, and let it go.
fn seize(pid: i32, options: u64) { assert_eq!(pt(SEIZE, pid, 0, options), 0, "seize"); }

/// A child that is traced from its first system call on: it waits on a pipe until it is.
struct Traced { pid: i32, log: String }
impl Traced {
    fn start(options: u64, body: impl FnOnce()) -> Self {
        let (r, w) = pipe();
        let pid = child(|| {
            let mut byte = 0u8;
            sc(nr::READ, &[r, &raw mut byte as u64, 1]);
            body();
        });
        seize(pid, O_SYSGOOD | O_EXITKILL | options);
        assert_eq!(pt(INTERRUPT, pid, 0, 0), 0, "interrupt");
        let mut traced = Self { pid, log: String::new() };
        let status = wait(pid);
        let _ = writeln!(traced.log, "first: {} {}", status_text(status), siginfo_text(pid));
        // The read that INTERRUPT broke off is made once more: at its end the program begins.
        assert_eq!(pt(SYSCALL, pid, 0, 0), 0);
        let status = wait(pid);
        let _ = writeln!(traced.log, "again: {} {}", status_text(status), info_text(pid));
        assert_eq!(sc(nr::WRITE, &[w, c"x".as_ptr() as u64, 1]), 1);
        sc(nr::CLOSE, &[r]);
        sc(nr::CLOSE, &[w]);
        assert_eq!(pt(SYSCALL, pid, 0, 0), 0);
        wait(pid);
        traced
    }
    fn say(&mut self, text: impl AsRef<str>) { let _ = writeln!(self.log, "{}", text.as_ref()); }
    /// Let it go on, and write down its next stop.
    fn next(&mut self, how: u64, give: i32) -> i32 {
        let result = pt(how, self.pid, 0, give as u64);
        if result != 0 { self.say(format!("resume: {}", errno(result))); }
        let status = wait(self.pid);
        self.show(status);
        status
    }
    fn show(&mut self, status: i32) {
        let mut line = status_text(status);
        if stopped(status) {
            let _ = write!(line, "; {}; {}", siginfo_text(self.pid), info_text(self.pid));
        }
        self.say(line);
    }
    /// Go on from call to call until it has ended, giving it each signal.
    fn run(&mut self, how: u64) {
        let mut give = 0;
        for _ in 0..200 {
            let status = self.next(how, give);
            if !stopped(status) { return; }
            let signal = status >> 8 & 0xff;
            give = if status >> 16 == 0 && signal != 0x85 { signal } else { 0 };
        }
        kill(self.pid, SIGKILL);
        self.say("still running");
    }
}

/// The handler of every signal that these programs catch. It counts them.
static CAUGHT: AtomicU32 = AtomicU32::new(0);
extern "C" fn caught(_: i32) { CAUGHT.fetch_add(1, Ordering::Relaxed); }

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(".globl ptrace_cases_return", "ptrace_cases_return:", "mov eax, 15", "syscall", "ud2");
#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(".globl ptrace_cases_return", "ptrace_cases_return:", "mov x8, #139", "svc #0", "brk #1");
unsafe extern "C" { fn ptrace_cases_return(); }
const SA_RESTART: u64 = 0x1000_0000;
const SA_RESTORER: u64 = 0x0400_0000;
fn action(signal: i32, handler: u64, flags: u64) -> i64 {
    // Linux on ARM64 brings its own return, and takes one that a program names.
    let action = [handler, flags | SA_RESTORER, ptrace_cases_return as *const () as u64, 0];
    sc(nr::SIGACTION, &[signal as u64, action.as_ptr() as u64, 0, 8])
}
fn catch(signal: i32, flags: u64) { action(signal, caught as *const () as u64, flags); }

fn calls() -> String {
    let mut t = Traced::start(0, || {
        sc(nr::GETPPID, &[]);
        sc(nr::CLOSE, &[999]);
        sc(nr::GETUID, &[1, 2, 3, 4, 5, 6]);
        exit(3);
    });
    // The numbers, arguments, and addresses are the program's.
    let status = t.next(SYSCALL, 0);
    let (_, enter) = info(t.pid);
    t.next(SYSCALL, 0);
    let (_, leave) = info(t.pid);
    let parent = getpid() as u64;
    t.say(format!("result is the parent {}", leave[3] == parent));
    t.say(format!("addresses {} {}", enter[1] == leave[1] && enter[1] != 0, enter[2] == leave[2] && enter[2] != 0));
    // AUDIT_ARCH_X86_64 or AUDIT_ARCH_AARCH64.
    let arch = if cfg!(target_arch = "x86_64") { 0xc000_003e } else { 0xc000_00b7 };
    t.say(format!("arch {} op bits {}", enter[0] >> 32 == arch, enter[0] >> 8 & 0xff_ffff));
    t.say(format!("status {status:#x}"));
    for _ in 0..3 { t.next(SYSCALL, 0); }
    let (_, enter) = info(t.pid);
    t.say(format!("arguments {:?}", &enter[4..10]));
    let mut short = [0xaau8; 88];
    let size = pt(GET_SYSCALL_INFO, t.pid, 24, short.as_mut_ptr() as u64);
    t.say(format!("short record {size}, untouched after {}", short[24..].iter().all(|&byte| byte == 0xaa)));
    t.say(format!("no room {}", pt(GET_SYSCALL_INFO, t.pid, 0, 0)));
    t.run(SYSCALL);
    t.log
}

fn traceme_exec() -> String {
    let mut log = String::new();
    for options in [O_SYSGOOD | O_EXEC, 0] {
        let pid = child(|| {
            let first = pt(TRACEME, 0, 0, 0);
            let again = pt(TRACEME, 0, 0, 0);
            if first != 0 || again != -1 { exit(9); }
            kill(getpid(), SIGSTOP);
            let arguments = [c"/bin/true".as_ptr(), core::ptr::null()];
            sc(nr::EXECVE, &[arguments[0] as u64, arguments.as_ptr() as u64, &raw const arguments[1] as u64]);
            exit(8);
        });
        let mut t = Traced { pid, log: String::new() };
        // Its tracer hears of the stop without WUNTRACED.
        let (got, status) = wait_as(pid, 0);
        t.say(format!("reported {}", got == i64::from(pid)));
        t.show(status);
        t.say(format!("options {}", plain(pt(SETOPTIONS, pid, 0, options))));
        t.next(SYSCALL, 0);
        t.next(SYSCALL, 0);
        t.next(SYSCALL, 0);
        t.say(format!("message is its own number {}", message(pid) == i64::from(pid)));
        // The program's first call, whichever its C library makes.
        assert_eq!(pt(SYSCALL, pid, 0, 0), 0);
        t.say(status_text(wait(pid)));
        t.say(format!("detach {}", plain(pt(DETACH, pid, 0, 0))));
        t.say(status_text(wait(pid)));
        log += &t.log;
    }
    log
}

const CLONE_VM: u64 = 0x100;
const CLONE_VFORK: u64 = 0x4000;
const THREAD: u64 = 0x100 | 0x200 | 0x400 | 0x800 | 0x1_0000 | 0x4_0000;

/// A stack for a thread or a child of vfork.
fn stack() -> u64 {
    let base = sc(nr::MMAP, &[0, 65536, 3, 0x22, u64::MAX, 0]);
    assert!(base > 0, "mmap");
    base as u64 + 65536
}
/// Where Breenix's clone starts a thread: at the function that its third argument names, with the fourth as
/// its argument. Linux ignores both, and starts it after the call.
extern "C" fn started(body: extern "C" fn()) -> ! {
    body();
    sc(nr::EXIT, &[0]);
    unreachable!()
}
/// Make a thread, or a child, that runs `body` on a stack of its own and then ends.
fn clone_with(flags: u64, stack: u64, body: extern "C" fn()) -> i64 {
    let top = (stack - 16) as *mut u64;
    // SAFETY: the word is on the new stack, which nobody uses yet.
    unsafe { top.write(body as *const () as u64) };
    let result: i64;
    // SAFETY: the new thread runs only `body` on its own stack, and then exits.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("svc #0", "cbnz x0, 2f", "ldr x9, [sp]", "blr x9", "mov x0, #0", "mov x8, #93", "svc #0", "2:",
            in("x8") nr::CLONE, inlateout("x0") flags => result, in("x1") top, in("x2") started as *const (),
            in("x3") body as *const (), in("x4") 0,
            lateout("x9") _, lateout("x30") _, clobber_abi("C"));
    }
    // SAFETY: as above.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("syscall", "test rax, rax", "jnz 2f", "pop rax", "call rax", "xor edi, edi", "mov eax, 60",
            "syscall", "2:", inlateout("rax") nr::CLONE as i64 => result, in("rdi") flags, in("rsi") top,
            in("rdx") started as *const (), in("r10") body as *const (), in("r8") 0, clobber_abi("C"));
    }
    result
}
extern "C" fn a_call() { sc(nr::GETUID, &[]); }

fn children() -> String {
    let all = O_FORK | O_VFORK | O_CLONE | O_VFORKDONE | O_EXIT;
    let mut t = Traced::start(all, || {
        let (one, two) = (stack(), stack());
        let forked = child(|| { sc(nr::GETPPID, &[]); });
        wait(forked);
        let vforked = clone_with(CLONE_VM | CLONE_VFORK | SIGCHLD as u64, one, a_call);
        wait(vforked as i32);
        clone_with(THREAD, two, a_call);
        sleep_ms(300);
        exit(4);
    });
    let mut log = String::new();
    let mut give = 0;
    let mut maker = 0;
    // Each new one is followed to its end before its maker goes on, but for vfork, whose maker cannot.
    loop {
        let status = { pt(SYSCALL, t.pid, 0, give as u64); wait(t.pid) };
        let event = status >> 16;
        give = 0;
        if !stopped(status) { t.show(status); break; }
        let sig = status >> 8 & 0xff;
        // The calls between the events are not part of this.
        if sig == 0x85 { continue; }
        t.show(status);
        if event == 0 { give = sig; continue; }
        if event == 5 { t.say(format!("message is the child {}", message(t.pid) == maker)); continue; }
        if event == 6 { t.say(format!("message {:#x}", message(t.pid))); continue; }
        let new = message(t.pid);
        maker = new;
        let _ = writeln!(log, "after {}", status_text(status));
        let mut n = Traced { pid: new as i32, log: String::new() };
        let first = wait(n.pid);
        n.show(first);
        for _ in 0..40 {
            pt(SYSCALL, n.pid, 0, 0);
            let status = wait(n.pid);
            n.show(status);
            if status >> 16 == 6 { n.say(format!("message {:#x}", message(new as i32))); }
            if !stopped(status) { break; }
        }
        log += &n.log;
    }
    t.log + &log
}

fn signals() -> String {
    let mut t = Traced::start(0, || {
        catch(SIGUSR1, 0);
        action(SIGUSR2, 1, 0);
        // Caught, ignored, and one whose default is to be ignored.
        for signal in [SIGUSR1, SIGUSR2, SIGCHLD] { kill(getpid(), signal); }
        // What the tracer makes of a signal: nothing, another, and one with a word of its own.
        let before = CAUGHT.load(Ordering::Relaxed);
        kill(getpid(), SIGTERM);
        kill(getpid(), SIGTERM);
        let after = CAUGHT.load(Ordering::Relaxed);
        if after != before + 1 { exit(7); }
        // One that is blocked comes when it is let in.
        let mask = 1u64 << (SIGUSR1 - 1);
        sc(nr::SIGPROCMASK, &[0, &raw const mask as u64, 0, 8]);
        kill(getpid(), SIGUSR1);
        sc(nr::GETUID, &[]);
        sc(nr::SIGPROCMASK, &[1, &raw const mask as u64, 0, 8]);
        // A fault. A program's own library may catch it for its stacks.
        action(SIGSEGV, 0, 0);
        // SAFETY: it is not: the program is to end here.
        unsafe { (8 as *mut u32).write_volatile(1) };
        exit(6);
    });
    let mut give = 0;
    let (mut terms, mut ones, mut calls) = (0, 0, 0);
    for _ in 0..80 {
        let status = t.next(SYSCALL, give);
        give = 0;
        if !stopped(status) { break; }
        let sig = status >> 8 & 0xff;
        if sig == 0x85 && ones == 2 {
            // One that the tracer gives where a call begins, and one where it ends, though the program ignores it.
            calls += 1;
            give = if calls <= 2 { SIGUSR2 } else { 0 };
        }
        if status >> 16 != 0 || sig == 0x85 { continue; }
        give = sig;
        if sig == SIGUSR1 { ones += 1; }
        if sig == SIGTERM {
            terms += 1;
            give = if terms == 1 { 0 } else { SIGUSR1 };
        }
        if sig == SIGSEGV {
            let (_, words) = siginfo(t.pid);
            t.say(format!("fault at {:#x}", words[4]));
        }
    }
    // One in the place of another comes from the tracer, which is another user than the program here.
    let (r, w) = pipe();
    let mut other = Traced::start(0, || {
        SENDER.store(w as u32, Ordering::Relaxed);
        become_user([1000; 3], [1000; 3]);
        action(SIGUSR1, sent as *const () as u64, 4);
        kill(getpid(), SIGTERM);
    });
    other.log.clear();
    other.next(CONT, 0);
    other.next(CONT, SIGUSR1);
    let mut from = [0i32; 2];
    sc(nr::READ, &[r, from.as_mut_ptr() as u64, 8]);
    other.say(format!("from the tracer {}, its user {}", from[0] == getpid(), from[1] == sc(nr::GETUID, &[]) as i32));
    t.log + &other.log
}
/// The descriptor to which `sent` writes the sender's number and user.
static SENDER: AtomicU32 = AtomicU32::new(0);
extern "C" fn sent(_: i32, info: *const [i32; 32], _: *const u8) {
    // SAFETY: the kernel gives a handler with SA_SIGINFO the address of the signal's record.
    let from = unsafe { &raw const (*info)[4] };
    sc(nr::WRITE, &[u64::from(SENDER.load(Ordering::Relaxed)), from as u64, 8]);
}

/// One program for each call that a signal breaks off: with a signal that is ignored, one that is caught, and an
/// INTERRUPT. What the call returned at the end is the exit status.
fn restarts() -> String {
    let mut log = String::new();
    type Wait = (&'static str, fn(u64, u64) -> i64);
    fn time(ms: u64) -> [u64; 2] { [ms / 1000, ms % 1000 * 1_000_000] }
    let waits: &[Wait] = &[
        ("read", |r, _| { let mut byte = 0u8; sc(nr::READ, &[r, &raw mut byte as u64, 1]) }),
        ("nanosleep", |_, _| { let t = time(400); sc(nr::NANOSLEEP, &[t.as_ptr() as u64, 0]) }),
        ("clock_nanosleep", |_, _| { let t = time(400); sc(nr::CLOCK_NANOSLEEP, &[1, 0, t.as_ptr() as u64, 0]) }),
        ("ppoll", |r, _| { let t = time(400); let fds = [r | 1 << 32]; sc(nr::PPOLL, &[fds.as_ptr() as u64, 1, t.as_ptr() as u64, 0]) }),
        ("ppoll for good", |r, _| { let fds = [r | 1 << 32]; sc(nr::PPOLL, &[fds.as_ptr() as u64, 1, 0, 0]) }),
        ("pselect6", |_, _| { let t = time(400); sc(nr::PSELECT6, &[0, 0, 0, 0, t.as_ptr() as u64, 0]) }),
        ("epoll_pwait", |_, _| {
            let e = sc(nr::EPOLL_CREATE1, &[0]) as u64;
            let mut events = [0u32; 4];
            sc(nr::EPOLL_PWAIT, &[e, events.as_mut_ptr() as u64, 1, 400, 0, 8])
        }),
        ("futex", |_, _| { let word = 0u32; sc(nr::FUTEX, &[&raw const word as u64, 0, 0, 0]) }),
        ("futex with a time", |_, _| { let word = 0u32; let t = time(400); sc(nr::FUTEX, &[&raw const word as u64, 0, 0, t.as_ptr() as u64]) }),
        ("rt_sigsuspend", |_, _| { let mask = 0u64; sc(nr::SIGSUSPEND, &[&raw const mask as u64, 8]) }),
        ("rt_sigtimedwait", |_, _| {
            let (mask, t) = (1u64 << (SIGHUP - 1), time(400));
            sc(nr::SIGTIMEDWAIT, &[&raw const mask as u64, 0, t.as_ptr() as u64, 8])
        }),
        ("wait4", |_, w| {
            let pid = child(|| { sleep_ms(400); let _ = w; });
            i64::from(sc(nr::WAIT4, &[pid as u64, 0, 0, 0]) != i64::from(pid))
        }),
    ];
    // Each call has a tracer of its own, and all of them run at once: most of the time is waiting.
    let tracers: Vec<_> = waits.iter().map(|&(what, call)| {
        let (r, w) = pipe();
        let pid = child(|| {
            let text = restarts_of(what, call);
            let mut rest = text.as_bytes();
            while !rest.is_empty() {
                let wrote = sc(nr::WRITE, &[w, rest.as_ptr() as u64, rest.len() as u64]);
                if wrote <= 0 { exit(1); }
                rest = &rest[wrote as usize..];
            }
        });
        sc(nr::CLOSE, &[w]);
        (pid, r)
    }).collect();
    for (pid, r) in tracers {
        let mut piece = [0u8; 4096];
        loop {
            let got = sc(nr::READ, &[r, piece.as_mut_ptr() as u64, piece.len() as u64]);
            if got <= 0 { break; }
            log += &String::from_utf8_lossy(&piece[..got as usize]);
        }
        sc(nr::CLOSE, &[r]);
        wait(pid);
    }
    log
}

fn restarts_of(what: &str, call: fn(u64, u64) -> i64) -> String {
    let mut log = String::new();
    for by in ["ignored", "caught", "caught, restart", "interrupt"] {
        let _ = writeln!(log, "{what}, {by}:");
        // These would wait for good: end them with a caught signal.
        let (r, w) = pipe();
        let mut t = Traced::start(0, || {
            catch(SIGUSR1, if by.ends_with("restart") { SA_RESTART } else { 0 });
            catch(SIGUSR2, 0);
            action(SIGHUP, 1, 0);
            let result = call(r, w);
            exit(if result >= 0 { 0 } else { (-result) as u64 });
        });
        t.log.clear();
        // To where it waits: the last call that it begins.
        let mut ended = false;
        loop {
            pt(SYSCALL, t.pid, 0, 0);
            sleep_ms(60);
            let (got, status) = wait_as(t.pid, WALL | WNOHANG);
            if got == 0 { break; }
            if !stopped(status) { t.show(status); ended = true; break; }
        }
        if ended { log += &t.log; continue; }
        match by {
            "ignored" => { kill(t.pid, SIGHUP); }
            "interrupt" => { pt(INTERRUPT, t.pid, 0, 0); }
            _ => { kill(t.pid, SIGUSR1); }
        }
        let mut status = wait(t.pid);
        let mut endings = 0;
        for _ in 0..30 {
            t.show(status);
            if !stopped(status) { break; }
            let sig = status >> 8 & 0xff;
            let give = if status >> 16 == 0 && sig != 0x85 { sig } else { 0 };
            pt(SYSCALL, t.pid, 0, give as u64);
            // One that is made once more and waits for good is ended by a caught signal.
            let mut waited = 0;
            status = loop {
                let (got, status) = wait_as(t.pid, WALL | WNOHANG);
                if got != 0 { break status; }
                sleep_ms(20);
                waited += 1;
                if waited == 50 {
                    endings += 1;
                    t.say("waits: end it");
                    kill(t.pid, if endings == 1 { SIGUSR2 } else { SIGKILL });
                }
            };
        }
        sc(nr::CLOSE, &[r]);
        sc(nr::CLOSE, &[w]);
        log += &t.log;
    }
    log
}

fn group_stop() -> String {
    let mut log = String::new();
    // Stopped by a signal, left stopped with LISTEN, and continued.
    let body = || {
        // A group whose parent is in another one of the session, so that SIGTSTP counts.
        sc(nr::SETPGID, &[0, 0]);
        let me = getpid();
        kill(me, SIGTSTP);
        sc(nr::GETUID, &[]);
        kill(me, SIGSTOP);
        sc(nr::GETEUID, &[]);
    };
    let mut t = Traced::start(0, body);
    for _ in 0..4 { t.next(SYSCALL, 0); }
    for signal in [SIGTSTP, SIGSTOP] {
        // The kill, its end, and the signal, which it is given.
        t.next(SYSCALL, 0);
        t.next(SYSCALL, 0);
        let status = t.next(SYSCALL, 0);
        t.say(format!("the signal {}", status >> 8 & 0xff == signal));
        t.next(SYSCALL, signal);
        t.say(format!("listen {}", plain(pt(LISTEN, t.pid, 0, 0))));
        t.say(format!("a request while it listens {}", errno(info(t.pid).0)));
        t.say(format!("nothing more {:?}", wait_as(t.pid, WALL | WNOHANG)).replace(", 0)", ")"));
        if signal == SIGSTOP {
            t.say(format!("interrupt {}", plain(pt(INTERRUPT, t.pid, 0, 0))));
            let status = wait(t.pid);
            t.show(status);
            pt(LISTEN, t.pid, 0, 0);
        }
        kill(t.pid, SIGCONT);
        let status = wait(t.pid);
        t.show(status);
        let status = t.next(SYSCALL, 0);
        t.say(format!("and SIGCONT {}", status >> 8 & 0xff == SIGCONT));
        // The call after it.
        t.next(SYSCALL, SIGCONT);
        t.next(SYSCALL, 0);
        t.say(state(t.pid));
    }
    t.run(SYSCALL);
    log += &t.log;

    // One that is let go from its stop runs on, and a tracer without SEIZE sees no event.
    log += "without seize\n";
    let pid = child(|| {
        pt(TRACEME, 0, 0, 0);
        kill(getpid(), SIGSTOP);
        body();
    });
    let mut t = Traced { pid, log: String::new() };
    t.show(wait(pid));
    t.next(CONT, 0);
    t.next(CONT, SIGTSTP);
    t.next(CONT, 0);
    t.next(CONT, 0);
    log += &t.log;

    // A signal to go on, for one that is not stopped.
    log += "running\n";
    let mut t = Traced::start(0, || { sleep_ms(100); });
    pt(CONT, t.pid, 0, 0);
    sleep_ms(30);
    kill(t.pid, SIGCONT);
    t.show(wait(t.pid));
    t.run(CONT);
    log += &t.log;

    // The parent, which is not the tracer, still hears of a stop that is let through.
    log += "parent\n";
    let (r, w) = pipe();
    let pid = child(|| { let mut byte = 0u8; sc(nr::READ, &[r, &raw mut byte as u64, 1]); });
    let tracer = child(|| {
        seize(pid, 0);
        kill(pid, SIGSTOP);
        wait(pid);
        pt(CONT, pid, 0, SIGSTOP as u64);
        wait(pid);
        pt(LISTEN, pid, 0, 0);
        wait(pid);
        pt(CONT, pid, 0, 0);
        wait(pid);
        pt(CONT, pid, 0, SIGCONT as u64);
        wait(pid);
    });
    let (got, status) = wait_as(pid, WUNTRACED);
    let _ = writeln!(log, "{} {}", got == i64::from(pid), status_text(status));
    kill(pid, SIGCONT);
    let (got, status) = wait_as(pid, 8);
    let _ = writeln!(log, "{} {}", got == i64::from(pid), status_text(status));
    sc(nr::WRITE, &[w, c"x".as_ptr() as u64, 1]);
    let _ = writeln!(log, "{} {}", status_text(wait(pid)), status_text(wait(tracer)));
    log
}

const NT_PRSTATUS: u64 = 1;
#[cfg(target_arch = "aarch64")]
const NT_ARM_SYSTEM_CALL: u64 = 0x404;
#[cfg(target_arch = "aarch64")]
const WORDS: usize = 34;
#[cfg(target_arch = "x86_64")]
const WORDS: usize = 27;
/// The word of the result, and of the first argument.
const RESULT: usize = if cfg!(target_arch = "x86_64") { 10 } else { 0 };
const FIRST: usize = if cfg!(target_arch = "x86_64") { 14 } else { 0 };
const POINTER: usize = if cfg!(target_arch = "x86_64") { 16 } else { 32 };

fn registers(pid: i32) -> (i64, u64, [u64; WORDS]) {
    let mut words = [0u64; WORDS];
    let mut piece = [words.as_mut_ptr() as u64, size_of_val(&words) as u64];
    let result = pt(GETREGSET, pid, NT_PRSTATUS, piece.as_mut_ptr() as u64);
    (result, piece[1], words)
}
fn set_registers(pid: i32, words: &[u64]) -> i64 {
    let mut piece = [words.as_ptr() as u64, size_of_val(words) as u64];
    pt(SETREGSET, pid, NT_PRSTATUS, piece.as_mut_ptr() as u64)
}
fn set_number(pid: i32, number: i32) -> i64 {
    #[cfg(target_arch = "aarch64")]
    {
        let mut piece = [&raw const number as u64, 4];
        pt(SETREGSET, pid, NT_ARM_SYSTEM_CALL, piece.as_mut_ptr() as u64)
    }
    #[cfg(target_arch = "x86_64")]
    {
        let (_, _, mut words) = registers(pid);
        words[15] = i64::from(number) as u64;
        set_registers(pid, &words)
    }
}

fn change_call() -> String {
    let mut t = Traced::start(0, || {
        // No call, another result, another call, another argument, and a result given to no call.
        if sc(nr::GETPPID, &[]) != -38 { exit(1); }
        if sc(nr::GETPPID, &[]) != 1234 { exit(2); }
        if sc(nr::CLOSE, &[999]) != sc(nr::GETPID, &[]) { exit(3); }
        let (r, w) = pipe();
        if sc(nr::CLOSE, &[999]) != 0 || sc(nr::WRITE, &[w, 0, 0]) != -9 { exit(4); }
        if sc(nr::CLOSE, &[r]) != -13 { exit(5); }
        if sc(nr::CLOSE, &[r]) != 0 { exit(6); }
        exit(0);
    });
    let enter = |t: &mut Traced| { pt(SYSCALL, t.pid, 0, 0); wait(t.pid); };
    enter(&mut t);
    t.say(format!("number {}", plain(set_number(t.pid, -1))));
    t.next(SYSCALL, 0);
    enter(&mut t);
    enter(&mut t);
    let (got, size, mut words) = registers(t.pid);
    t.say(format!("registers {got} all {}", size == 8 * WORDS as u64));
    words[RESULT] = 1234;
    t.say(format!("set {}", plain(set_registers(t.pid, &words))));
    t.say(info_text(t.pid));
    enter(&mut t);
    set_number(t.pid, nr::GETPID as i32);
    t.say(info_text(t.pid));
    enter(&mut t);
    enter(&mut t);
    enter(&mut t);
    // The pipe.
    enter(&mut t);
    enter(&mut t);
    enter(&mut t);
    let (_, _, mut words) = registers(t.pid);
    let fds = {
        let mut link = 4;
        while std::fs::read_link(format!("/proc/{}/fd/{link}", t.pid)).is_ok() { link += 1; }
        link - 1
    };
    words[FIRST] = fds;
    set_registers(t.pid, &words);
    // On ARM64 the first argument goes on being given as it was.
    assert_eq!(info(t.pid).1[4], if cfg!(target_arch = "x86_64") { fds } else { 999 }, "the call's first argument");
    enter(&mut t);
    t.say(info_text(t.pid));
    enter(&mut t);
    enter(&mut t);
    t.say(info_text(t.pid));
    // One that does not run fails as the tracer says.
    enter(&mut t);
    set_number(t.pid, -1);
    enter(&mut t);
    let (_, _, mut words) = registers(t.pid);
    words[RESULT] = -13i64 as u64;
    set_registers(t.pid, &words);
    t.say(info_text(t.pid));
    t.run(SYSCALL);
    let mut log = t.log;
    // A sleep that an interruption broke off is not made once more, and the next one, from the same place, takes only
    // its own time.
    log += "a sleep left out\n";
    let mut t = Traced::start(0, || { for ms in [3000, 20] { nap(ms); } });
    t.log.clear();
    pt(SYSCALL, t.pid, 0, 0);
    wait(t.pid);
    pt(SYSCALL, t.pid, 0, 0);
    sleep_ms(60);
    pt(INTERRUPT, t.pid, 0, 0);
    t.show(wait(t.pid));
    t.next(SYSCALL, 0);
    t.next(SYSCALL, 0);
    set_number(t.pid, -1);
    t.next(SYSCALL, 0);
    let start = std::time::Instant::now();
    t.run(SYSCALL);
    t.say(format!("soon {}", start.elapsed().as_millis() < 1500));
    log + &t.log
}
/// `sleep_ms`, whose call is made from one place.
#[inline(never)]
fn nap(ms: u64) { sleep_ms(core::hint::black_box(ms)) }

/// A filter that answers getppid with TRACE and the data 77, and getuid with an error.
fn install_filter() { install_filter_of(nr::GETPPID) }
fn install_filter_of(traced: u64) {
    let insn = |code: u16, jt: u8, jf: u8, k: u32| u64::from(code) | u64::from(jt) << 16 | u64::from(jf) << 24 | u64::from(k) << 32;
    let program = [
        insn(0x20, 0, 0, 0),
        insn(0x15, 0, 1, traced as u32),
        insn(0x06, 0, 0, 0x7ff0_0000 | 77),
        insn(0x15, 0, 1, nr::GETUID as u32),
        insn(0x06, 0, 0, 0x0005_0000 | 13),
        insn(0x06, 0, 0, 0x7fff_0000),
    ];
    let head = [program.len() as u64, program.as_ptr() as u64];
    if sc(nr::PRCTL, &[38, 1, 0, 0, 0]) != 0 || sc(nr::SECCOMP, &[1, 0, head.as_ptr() as u64]) != 0 { exit(99); }
}

/// The argument of the call that a tracer skips, a number that no process has.
const ARGUMENT: u64 = 0x7fff_0007;
/// What a call that a tracer skips leaves for a result: x86-64 has put ENOSYS there before the
/// tracer looks, and on ARM64 the register of the result still holds the first argument.
const SKIPPED: i64 = if cfg!(target_arch = "x86_64") { -38 } else { ARGUMENT as i64 };

fn filter() -> String {
    let mut log = String::new();
    let body = || {
        install_filter();
        let first = sc(nr::GETPPID, &[]);
        sc(nr::GETUID, &[]);
        let second = sc(nr::GETPPID, &[ARGUMENT]);
        exit(if first > 0 && second == SKIPPED { 5 } else if first == -38 { 38 } else { 6 });
    };
    // With the event and a tracer that goes from event to event.
    let mut t = Traced::start(O_SECCOMP, body);
    t.next(CONT, 0);
    t.say(format!("message {}", message(t.pid)));
    // From the event on, the end of the call is a stop when the tracer asks for it.
    t.next(SYSCALL, 0);
    t.next(CONT, 0);
    set_number(t.pid, -1);
    t.next(CONT, 0);
    log += &t.log;
    // Beside the stops at each call.
    log += "with each call\n";
    let mut t = Traced::start(O_SECCOMP, body);
    t.run(SYSCALL);
    log += &t.log;
    // Without the event: the call fails, traced or not.
    log += "without the event\n";
    let mut t = Traced::start(0, body);
    t.run(CONT);
    log += &t.log;
    let _ = writeln!(log, "untraced {}", status_text(wait(child(body))));
    log
}

static WORD: AtomicU32 = AtomicU32::new(0x1234_5678);
#[repr(align(8))]
struct Room([u8; 64]);

fn transfer(number: u64, pid: i32, ours: &mut [u8], theirs: &[(u64, u64)]) -> i64 {
    let ours = [ours.as_mut_ptr() as u64, ours.len() as u64];
    sc(number, &[pid as u64, ours.as_ptr() as u64, 1, theirs.as_ptr() as u64, theirs.len() as u64, 0])
}

fn memory() -> String {
    let mut log = String::new();
    let mut room = Room(core::array::from_fn(|i| i as u8));
    let place = room.0.as_mut_ptr() as u64;
    let hole = sc(nr::MMAP, &[0, 8192, 3, 0x22, u64::MAX, 0]) as u64;
    // SAFETY: the page is this process's own.
    unsafe { (hole as *mut u8).write_volatile(7) };
    let word = &WORD as *const AtomicU32 as u64 & !7;
    let mut t = Traced::start(0, || {
        sc(nr::GETPPID, &[]);
        // What the tracer has written is this process's alone.
        // SAFETY: the array lives on.
        let changed = unsafe { (place as *const [u8; 64]).read_volatile() };
        let far = unsafe { ((hole + 4096) as *const u8).read_volatile() };
        exit(u64::from(changed[8]) + u64::from(changed[20]) + u64::from(far));
    });
    pt(SYSCALL, t.pid, 0, 0);
    wait(t.pid);
    let mut bytes = [0u8; 32];
    let _ = writeln!(log, "read {} {:?}", transfer(nr::PROCESS_VM_READV, t.pid, &mut bytes, &[(place, 3), (place + 10, 4)]), &bytes[..8]);
    let _ = writeln!(log, "read nothing {}", transfer(nr::PROCESS_VM_READV, t.pid, &mut bytes, &[(8, 3)]));
    let _ = writeln!(log, "read a part {}", transfer(nr::PROCESS_VM_READV, t.pid, &mut bytes, &[(place, 3), (8, 4)]));
    let _ = writeln!(log, "read across an end {}", transfer(nr::PROCESS_VM_READV, t.pid, &mut bytes, &[(hole + 8192 - 4, 4)]));
    let _ = writeln!(log, "flags {}", errno(sc(nr::PROCESS_VM_READV, &[t.pid as u64, 0, 0, 0, 0, 1])));
    let _ = writeln!(log, "too many {}", errno(sc(nr::PROCESS_VM_READV, &[t.pid as u64, 0, 0, bytes.as_ptr() as u64, 1025, 0])));
    let _ = writeln!(log, "no pieces {}", errno(sc(nr::PROCESS_VM_READV, &[t.pid as u64, 0, 0, 0, 0, 0])));
    let _ = writeln!(log, "nobody {}", errno(transfer(nr::PROCESS_VM_READV, 0x3fff_fff0, &mut bytes, &[(place, 3)])));
    let _ = writeln!(log, "peek {}", { let mut got = 0u64; format!("{} {:#x}", plain(pt(PEEKDATA, t.pid, place, &raw mut got as u64)), got) });
    let _ = writeln!(log, "peek nowhere {}", errno(pt(PEEKDATA, t.pid, 8, bytes.as_mut_ptr() as u64)));
    let _ = writeln!(log, "peek a static {}", plain(pt(PEEKDATA, t.pid, word, bytes.as_mut_ptr() as u64)));
    let _ = writeln!(log, "poke {}", plain(pt(POKEDATA, t.pid, place + 16, 0x0101_0109_0101_0101)));
    let _ = writeln!(log, "write {}", transfer(nr::PROCESS_VM_WRITEV, t.pid, &mut [100], &[(place + 8, 1)]));
    // A page that the program has never touched, and one that it may not write.
    let _ = writeln!(log, "write a new page {}", transfer(nr::PROCESS_VM_WRITEV, t.pid, &mut [20], &[(hole + 4096, 1)]));
    let text = memory as *const () as u64;
    let _ = writeln!(log, "write its code {}", errno(transfer(nr::PROCESS_VM_WRITEV, t.pid, &mut [20], &[(text, 1)])));
    let _ = writeln!(log, "poke nowhere {}", errno(pt(POKEDATA, t.pid, 8, 1)));
    let _ = writeln!(log, "mine is as it was {}", room.0 == core::array::from_fn(|i| i as u8));
    let (_, size, _) = registers(t.pid);
    let mut piece = [bytes.as_mut_ptr() as u64, 16];
    let _ = writeln!(log, "a part of the registers {} {} of all {}", plain(pt(GETREGSET, t.pid, NT_PRSTATUS, piece.as_mut_ptr() as u64)), piece[1], size == 8 * WORDS as u64);
    let _ = writeln!(log, "an odd size {}", errno({ piece[1] = 9; pt(GETREGSET, t.pid, NT_PRSTATUS, piece.as_mut_ptr() as u64) }));
    let _ = writeln!(log, "unknown registers {}", errno(pt(GETREGSET, t.pid, 0x9999, piece.as_mut_ptr() as u64)));
    let (_, words) = info(t.pid);
    let (_, _, all) = registers(t.pid);
    let _ = writeln!(log, "the same address {}", all[POINTER] == words[1]);
    t.log.clear();
    t.run(SYSCALL);
    log + &t.log
}

fn requests() -> String {
    let mut log = String::new();
    let mut t = Traced::start(0, || { sleep_ms(200); sc(nr::GETPPID, &[]); });
    let pid = t.pid;
    let mut say = |what: &str, result: i64| { let _ = writeln!(log, "{what}: {}", plain(result)); };
    say("seize again", pt(SEIZE, pid, 0, 0));
    say("attach again", pt(ATTACH, pid, 0, 0));
    say("options that are not", pt(SETOPTIONS, pid, 0, 0x4000));
    say("options", pt(SETOPTIONS, pid, 0, O_SYSGOOD | O_EXITKILL));
    say("listen without a group stop", pt(LISTEN, pid, 0, 0));
    say("a signal that is not", pt(CONT, pid, 0, 65));
    say("a request that is not", pt(77, pid, 0, 0));
    say("no address for siginfo", pt(GETSIGINFO, pid, 0, 8));
    say("no address for a message", pt(GETEVENTMSG, pid, 0, 8));
    let mut mask = 0u64;
    say("mask", pt(GETSIGMASK, pid, 8, &raw mut mask as u64));
    say("mask of another size", pt(GETSIGMASK, pid, 4, &raw mut mask as u64));
    mask = u64::MAX;
    say("set mask", pt(SETSIGMASK, pid, 8, &raw const mask as u64));
    say("mask again", pt(GETSIGMASK, pid, 8, &raw mut mask as u64));
    let _ = writeln!(log, "without KILL and STOP {:#x}", !mask);
    let mut say = |what: &str, result: i64| { let _ = writeln!(log, "{what}: {}", plain(result)); };
    mask = 0;
    pt(SETSIGMASK, pid, 8, &raw const mask as u64);
    pt(CONT, pid, 0, 0);
    sleep_ms(50);
    // It runs, so only INTERRUPT is for it.
    say("continue one that runs", pt(CONT, pid, 0, 0));
    say("registers of one that runs", registers(pid).0);
    say("info of one that runs", info(pid).0);
    say("peek at one that runs", pt(PEEKDATA, pid, 0, 0));
    say("interrupt", pt(INTERRUPT, pid, 0, 0));
    t.show(wait(pid));
    say("nobody", pt(CONT, 0x3fff_fff0, 0, 0));
    say("seize nobody", pt(SEIZE, 0x3fff_fff0, 0, 0));
    say("seize with an address", pt(SEIZE, pid, 1, 0));
    let other = child(|| sleep_ms(3000));
    say("continue one that is not traced", pt(CONT, other, 0, 0));
    say("interrupt one that is not traced", pt(INTERRUPT, other, 0, 0));
    say("seize with options that are not", pt(SEIZE, other, 0, 0x4000));
    say("seize with an address", pt(SEIZE, other, 1, 0));
    say("seize itself", pt(SEIZE, getpid(), 0, 0));
    say("attach itself", pt(ATTACH, getpid(), 0, 0));
    say("attach", pt(ATTACH, other, 0, 0));
    let status = wait(other);
    let _ = writeln!(log, "{} {}", status_text(status), siginfo_text(other));
    let mut say = |what: &str, result: i64| { let _ = writeln!(log, "{what}: {}", plain(result)); };
    say("interrupt one that was attached", pt(INTERRUPT, other, 0, 0));
    say("listen to one that was attached", pt(LISTEN, other, 0, 0));
    say("kill", pt(KILL, other, 0, 0));
    let _ = writeln!(log, "{}", status_text(wait(other)));
    let done = child(|| {});
    sleep_ms(50);
    let _ = writeln!(log, "seize one that has ended: {}", plain(pt(SEIZE, done, 0, 0)));
    wait(done);
    t.run(CONT);
    log + &t.log
}

/// waitid's answer: whose it is, and its signal, code, and status.
fn waitid(kind: u64, id: i32, options: u64) -> String {
    let mut words = [0i32; 32];
    match sc(nr::WAITID, &[kind, id as u64, words.as_mut_ptr() as u64, options, 0]) {
        0 if words[0] == 0 => "nothing".into(),
        0 => format!("signo {} code {} status {:#x} right one {}", words[0], words[2], words[6], words[4] == id),
        error => errno(error),
    }
}
static SEEN: AtomicI32 = AtomicI32::new(0);
static TARGET: AtomicI32 = AtomicI32::new(0);
extern "C" fn wait_in_thread() {
    let target = TARGET.load(Ordering::Relaxed);
    let (all, _) = wait_as(target, WALL | WNOHANG | WNOTHREAD);
    SEEN.store(if all < 0 { all as i32 } else { 1 }, Ordering::Release);
}

fn waits() -> String {
    let mut log = String::new();
    let mut t = Traced::start(0, || {
        sc(nr::GETPPID, &[]);
        exit(9);
    });
    pt(SYSCALL, t.pid, 0, 0);
    sleep_ms(50);
    // waitid with WNOWAIT, and then for good, and then nothing.
    let _ = writeln!(log, "{}", waitid(1, t.pid, 0x0100_0000 | 2 | 1));
    let _ = writeln!(log, "{}", waitid(1, t.pid, 4 | 1));
    let _ = writeln!(log, "{}", waitid(1, t.pid, 2 | 1));
    let _ = writeln!(log, "{}", waitid(1, t.pid, 2 | 1));
    // A stop is told once, and a request finds it stopped all the same.
    let _ = writeln!(log, "{}", info_text(t.pid));
    pt(SYSCALL, t.pid, 0, 0);
    sleep_ms(50);
    // Another thread of the tracer may wait, but not when it asks for its own alone.
    TARGET.store(t.pid, Ordering::Relaxed);
    clone_with(THREAD, stack(), wait_in_thread);
    while SEEN.load(Ordering::Acquire) == 0 { sleep_ms(5); }
    let _ = writeln!(log, "another thread, its own alone: {}", errno(i64::from(SEEN.load(Ordering::Acquire))));
    t.show(wait(t.pid));
    // The parent hears of the end after the tracer has.
    t.run(SYSCALL);
    log += &t.log;
    log += "a tracer that is not the parent\n";
    let (r, w) = pipe();
    let (r2, w2) = pipe();
    let pid = child(|| { let mut byte = 0u8; sc(nr::READ, &[r, &raw mut byte as u64, 1]); exit(5); });
    let tracer = child(|| {
        seize(pid, 0);
        sc(nr::WRITE, &[w, c"x".as_ptr() as u64, 1]);
        sleep_ms(150);
        let mut byte = 0u8;
        sc(nr::READ, &[r2, &raw mut byte as u64, 1]);
        let status = wait(pid);
        exit(if status == 5 << 8 { 0 } else { 1 });
    });
    sleep_ms(100);
    let (got, _) = wait_as(pid, WNOHANG);
    let _ = writeln!(log, "before the tracer waits: {}", if got == 0 { "nothing".into() } else { errno(got) });
    sc(nr::WRITE, &[w2, c"x".as_ptr() as u64, 1]);
    let (got, status) = wait_as(pid, 0);
    let _ = writeln!(log, "after: {} {}", got == i64::from(pid), status_text(status));
    let _ = writeln!(log, "tracer: {}", status_text(wait(tracer)));
    let _ = writeln!(log, "no child: {}", errno(wait_as(-1, WALL).0));
    log
}

/// Wait for `TARGET` until it says something, or is no more to be waited for.
extern "C" fn wait_for_target() {
    let (got, status) = wait_as(TARGET.load(Ordering::Relaxed), WALL);
    SEEN.store(if got < 0 { got as i32 } else { status + 1 }, Ordering::Release);
}
/// In a tracer: run `act` while another thread waits for `pid`, and give what that thread got, or 999 when it still
/// waits a second later.
fn beside_a_wait(pid: i32, act: impl FnOnce()) -> i32 {
    TARGET.store(pid, Ordering::Relaxed);
    SEEN.store(0, Ordering::Relaxed);
    clone_with(THREAD, stack(), wait_for_target);
    sleep_ms(60);
    act();
    for _ in 0..100 {
        if SEEN.load(Ordering::Acquire) != 0 { break; }
        sleep_ms(10);
    }
    match SEEN.load(Ordering::Acquire) { 0 => 999, seen => seen }
}
fn seen_text(seen: i32) -> String {
    match seen { 999 => "still waits".into(), 1.. => status_text(seen - 1), error => errno(i64::from(error)) }
}

/// A thread of the program: it writes its number and then runs for as long as nobody ends its process.
static NUMBER: AtomicU32 = AtomicU32::new(0);
extern "C" fn worker() {
    write_number();
    loop { sleep_ms(1000); }
}

/// What a child, which runs `tracer`, says that it saw: it traces another child of this process.
fn ask(tracer: &dyn Fn() -> String) -> String {
    let (r, w) = pipe();
    let pid = child(|| {
        let text = tracer();
        sc(nr::WRITE, &[w, text.as_ptr() as u64, text.len() as u64]);
    });
    sc(nr::CLOSE, &[w]);
    let mut text = [0u8; 200];
    let size = sc(nr::READ, &[r, text.as_mut_ptr() as u64, 200]).max(0) as usize;
    sc(nr::CLOSE, &[r]);
    wait(pid);
    String::from_utf8_lossy(&text[..size]).into_owned()
}
/// A child whose second thread runs `body`, which first writes its number to `NUMBER`: the child, and that number.
fn with_thread(body: extern "C" fn()) -> (i32, i32) {
    let (r, w) = pipe();
    let pid = child(|| {
        NUMBER.store(w as u32, Ordering::Relaxed);
        clone_with(THREAD, stack(), body);
        loop { sleep_ms(1000); }
    });
    let mut number = 0i32;
    sc(nr::READ, &[r, &raw mut number as u64, 4]);
    sc(nr::CLOSE, &[r]);
    sc(nr::CLOSE, &[w]);
    (pid, number)
}
fn write_number() {
    let number = [sc(nr::GETTID, &[]) as i32];
    sc(nr::WRITE, &[u64::from(NUMBER.load(Ordering::Relaxed)), number.as_ptr() as u64, 4]);
}

extern "C" fn exec_later() {
    write_number();
    sleep_ms(300);
    exec_here();
}
/// A tracer has one thread of a program, not the first, and waits for it by its number, without PTRACE_O_TRACEEXEC.
/// The thread executes a program and goes on under the number of its process.
fn exec_takes_number() -> String {
    let mut log = String::new();
    let (pid, thread) = with_thread(exec_later);
    let _ = writeln!(log, "the thread's number: {}", ask(&|| {
        seize(thread, 0);
        seen_text(beside_a_wait(thread, || ()))
    }));
    let _ = writeln!(log, "the process: {}", status_text(wait(pid)));
    // The tracer goes on tracing it under its new number, and hears of its end.
    let (pid, thread) = with_thread(exec_later);
    let _ = writeln!(log, "the process, to the tracer: {}", ask(&|| {
        seize(thread, 0);
        sleep_ms(400);
        let (got, status) = wait_as(-1, WALL);
        format!("{} {}, then {}", got == i64::from(pid), status_text(status), errno(wait_as(-1, WALL).0))
    }));
    let _ = writeln!(log, "to its parent: {}", status_text(wait(pid)));
    log
}

/// The address of three words that two processes share: 0 says that the tracer's thread has its tracee, 1 starts the
/// end of both, and 2 is how many turns the tracee waits after that.
static SHARED: AtomicU64 = AtomicU64::new(0);
fn shared(word: usize) -> &'static AtomicU32 {
    // SAFETY: a page that `tracer_thread_ends` shares with its children, and keeps.
    unsafe { &*(SHARED.load(Ordering::Relaxed) as *const AtomicU32).add(word) }
}
fn spin_until_start() { while shared(1).load(Ordering::Acquire) == 0 { core::hint::spin_loop(); } }
extern "C" fn ends_at_start() {
    write_number();
    spin_until_start();
    for _ in 0..shared(2).load(Ordering::Relaxed) { core::hint::spin_loop(); }
}
static TRACEE: AtomicI32 = AtomicI32::new(0);
extern "C" fn traces_until_start() {
    seize(TRACEE.load(Ordering::Relaxed), 0);
    shared(0).store(1, Ordering::Release);
    spin_until_start();
}
/// One thread of a tracer has the tracee, a thread, and another waits for it. The first one ends, and the tracee at the
/// same time or not at all.
fn tracer_thread_ends() -> String {
    let mut log = String::new();
    let page = sc(nr::MMAP, &[0, 4096, 3, 0x21, u64::MAX, 0]);
    assert!(page > 0, "mmap");
    SHARED.store(page as u64, Ordering::Relaxed);
    let round = |turns: u32| {
        for (word, value) in [0, 0, turns].into_iter().enumerate() { shared(word).store(value, Ordering::Release); }
        let (pid, thread) = with_thread(ends_at_start);
        let seen = ask(&|| {
            TRACEE.store(thread, Ordering::Relaxed);
            clone_with(THREAD, stack(), traces_until_start);
            while shared(0).load(Ordering::Acquire) == 0 { sleep_ms(1); }
            seen_text(beside_a_wait(thread, || shared(1).store(1, Ordering::Release)))
        });
        kill(pid, SIGKILL);
        wait(pid);
        seen
    };
    let _ = writeln!(log, "it runs on: {}", round(u32::MAX));
    let seen: Vec<_> = (0..24).map(|n| round(n * 50)).collect();
    let known = |text: &String| matches!(text.as_str(), "exited 0" | "ECHILD");
    let _ = writeln!(log, "both end: {}", seen.iter().find(|text| !known(text)).map_or("each wait ended", |text| text));
    log
}

/// Several threads of a tracer, whose tracee is another's child; and a thread that is traced by its number.
fn tracer_threads() -> String {
    let mut log = String::new();
    // One thread lets the tracee go while another waits for it.
    let pid = child(|| sleep_ms(5000));
    let _ = writeln!(log, "let go: {}", ask(&|| {
        seize(pid, 0);
        pt(INTERRUPT, pid, 0, 0);
        wait(pid);
        seen_text(beside_a_wait(pid, || { pt(DETACH, pid, 0, 0); }))
    }));
    kill(pid, SIGKILL);
    wait(pid);
    // It ends while two threads wait for it: one of them hears of it, and then its parent.
    for _ in 0..3 {
        let pid = child(|| { sleep_ms(300); exit(5); });
        let told = ask(&|| {
            seize(pid, 0);
            let mut mine = 0;
            let seen = beside_a_wait(pid, || { mine = wait_as(pid, WALL).0 as i32; });
            let (one, other) = (mine == pid, seen == (5 << 8) + 1);
            format!("one of two {}, the other {}", one != other, if one { seen_text(seen) } else { errno(i64::from(mine)) })
        });
        let _ = writeln!(log, "ended: {told}");
        let (got, status) = wait_as(pid, 0);
        let _ = writeln!(log, "its parent: {} {}", got == i64::from(pid), status_text(status));
    }
    // A tracer that wants no zombies hears of the end all the same, and so does the parent after it.
    for (what, handler, flags) in [("ignored", 1, 0), ("no zombies", caught as *const () as u64, 2)] {
        let pid = child(|| { sleep_ms(200); exit(5); });
        let _ = writeln!(log, "{what}: {}", ask(&|| {
            action(SIGCHLD, handler, flags);
            seize(pid, 0);
            seen_text(beside_a_wait(pid, || ()))
        }));
        let (got, status) = wait_as(pid, 0);
        let _ = writeln!(log, "its parent: {} {}", got == i64::from(pid), status_text(status));
        // The parent itself, as the tracer, and then as one that is none any more.
        let _ = writeln!(log, "{what}, by its parent: {}", ask(&|| {
            action(SIGCHLD, handler, flags);
            let pid = child(|| { sleep_ms(200); exit(5); });
            seize(pid, 0);
            let (got, status) = wait_as(pid, WALL);
            let again = wait_as(pid, WALL).0;
            format!("{} {}, then {}", got == i64::from(pid), status_text(status), errno(again))
        }));
    }
    // A thread has one number, for itself, for the one who made it, for the event, and for the tracer.
    let (r, w) = pipe();
    let mut t = Traced::start(O_CLONE, || {
        NUMBER.store(w as u32, Ordering::Relaxed);
        let made = [clone_with(THREAD, stack(), worker) as i32];
        sc(nr::WRITE, &[w, made.as_ptr() as u64, 4]);
        loop { sleep_ms(1000); }
    });
    t.log.clear();
    t.next(CONT, 0);
    let event = message(t.pid) as i32;
    pt(DETACH, t.pid, 0, 0);
    wait(event);
    pt(DETACH, event, 0, 0);
    let mut numbers = [0i32; 2];
    for at in 0..2 { sc(nr::READ, &[r, &raw mut numbers[at] as u64, 4]); }
    t.say(format!("one number {}", numbers == [event; 2]));
    t.say(format!("seize {}", plain(pt(SEIZE, numbers[0], 0, 0))));
    t.say(format!("interrupt {}", plain(pt(INTERRUPT, numbers[0], 0, 0))));
    t.say(status_text(wait(numbers[0])));
    kill(t.pid, SIGKILL);
    wait(numbers[0]);
    wait_as(t.pid, WALL);
    log + &t.log
}

/// A program that computes, and makes no call, is stopped, and is traced from then on.
fn attach_stopped() -> String {
    let mut log = String::new();
    let shared = sc(nr::MMAP, &[0, 4096, 3, 0x21, u64::MAX, 0]);
    assert!(shared > 0, "mmap");
    // SAFETY: a page that this program shares with its children, and keeps.
    let words = unsafe { &*(shared as *const [AtomicU32; 2]) };
    for request in [SEIZE, ATTACH] {
        for word in words { word.store(0, Ordering::Relaxed); }
        let pid = child(|| {
            while words[1].load(Ordering::Relaxed) == 0 { words[0].fetch_add(1, Ordering::Relaxed); }
            exit(6);
        });
        while words[0].load(Ordering::Relaxed) == 0 { sleep_ms(1); }
        kill(pid, SIGSTOP);
        let (_, status) = wait_as(pid, WUNTRACED);
        let _ = writeln!(log, "{} {}", status_text(status), state(pid));
        let _ = writeln!(log, "attach {}", plain(pt(request, pid, 0, 0)));
        let mut status = None;
        for _ in 0..100 {
            let (got, now) = wait_as(pid, WALL | WNOHANG);
            if got != 0 { status = Some(now); break; }
            sleep_ms(10);
        }
        let Some(status) = status else {
            let _ = writeln!(log, "it never stops for its tracer");
            kill(pid, SIGKILL);
            wait(pid);
            continue;
        };
        let _ = writeln!(log, "{} {}", status_text(status), state(pid));
        let _ = writeln!(log, "registers {}", plain(registers(pid).0));
        // Let go, it is stopped as before, until SIGCONT.
        let _ = writeln!(log, "detach {}", plain(pt(DETACH, pid, 0, 0)));
        sleep_ms(50);
        let _ = writeln!(log, "{}", state(pid));
        words[1].store(1, Ordering::Relaxed);
        kill(pid, SIGCONT);
        let _ = writeln!(log, "{}", status_text(wait(pid)));
    }
    log
}

fn leave() -> String {
    let mut log = String::new();
    let body = || {
        catch(SIGUSR1, 0);
        kill(getpid(), SIGUSR2);
        sleep_ms(100);
        exit(u64::from(CAUGHT.load(Ordering::Relaxed)) + 40);
    };
    // Detached with another signal than the one it stopped for.
    let mut t = Traced::start(0, body);
    t.next(CONT, 0);
    t.say(format!("detach {}", plain(pt(DETACH, t.pid, 0, SIGUSR1 as u64))));
    t.say(format!("again {}", errno(pt(DETACH, t.pid, 0, 0))));
    t.say(status_text(wait(t.pid)));
    log += &t.log;
    // Detached between the start and the end of a call, which it makes.
    let mut t = Traced::start(0, || { sc(nr::GETPPID, &[]); exit(3); });
    t.next(SYSCALL, 0);
    t.say(format!("detach {}", plain(pt(DETACH, t.pid, 0, 0))));
    t.say(status_text(wait(t.pid)));
    log += &t.log;
    // Detached while its process is stopped: it stays stopped.
    let mut t = Traced::start(0, || { kill(getpid(), SIGSTOP); exit(3); });
    t.next(CONT, 0);
    t.next(CONT, SIGSTOP);
    t.say(format!("detach {}", plain(pt(DETACH, t.pid, 0, 0))));
    sleep_ms(50);
    t.say(format!("state {}", state(t.pid)));
    kill(t.pid, SIGCONT);
    t.say(status_text(wait(t.pid)));
    log += &t.log;
    // One that runs cannot be left.
    let t = Traced::start(0, || { sleep_ms(100); });
    pt(CONT, t.pid, 0, 0);
    sleep_ms(30);
    let _ = writeln!(log, "detach one that runs {}", errno(pt(DETACH, t.pid, 0, 0)));
    let _ = writeln!(log, "{}", status_text(wait(t.pid)));
    log
}

fn field(pid: i32, key: &str) -> String {
    let text = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    text.lines().find_map(|line| line.strip_prefix(key)).unwrap_or("none").trim().into()
}
fn state(pid: i32) -> String { field(pid, "State:") }

fn tracer_ends() -> String {
    let mut log = String::new();
    for (what, options, stop) in [
        ("in a stop", 0, true), ("while it runs", 0, false), ("in a stop, to be killed", O_EXITKILL, true),
        ("while it runs, to be killed", O_EXITKILL, false),
    ] {
        let pid = child(|| { for _ in 0..30 { sleep_ms(10); } exit(6); });
        let tracer = child(|| {
            seize(pid, options);
            if stop {
                pt(INTERRUPT, pid, 0, 0);
                wait(pid);
            }
        });
        wait(tracer);
        let _ = writeln!(log, "{what}: {}", status_text(wait(pid)));
    }
    // A tracer that ends without a wait for a tracee that has: the parent hears of it.
    let pid = child(|| { sleep_ms(50); exit(6); });
    let tracer = child(|| { seize(pid, 0); sleep_ms(120); });
    sleep_ms(80);
    let _ = writeln!(log, "held {}", wait_as(pid, WNOHANG).0);
    wait(tracer);
    let _ = writeln!(log, "then {}", status_text(wait(pid)));
    // Its process was stopped and stays so.
    let pid = child(|| { sleep_ms(300); exit(6); });
    let tracer = child(|| {
        seize(pid, 0);
        kill(pid, SIGSTOP);
        wait(pid);
        pt(CONT, pid, 0, SIGSTOP as u64);
        wait(pid);
    });
    wait(tracer);
    sleep_ms(30);
    let _ = writeln!(log, "stopped {}", state(pid));
    kill(pid, SIGCONT);
    let _ = writeln!(log, "{}", status_text(wait(pid)));
    log
}

fn killed() -> String {
    let mut log = String::new();
    // SIGKILL ends one that is in a stop, from anyone, at each kind of stop.
    for at in ["enter", "leave", "signal", "stop"] {
        let mut t = Traced::start(0, || { kill(getpid(), SIGUSR1); });
        t.log.clear();
        let steps = match at { "enter" => 1, "leave" => 2, _ => 3 };
        for _ in 0..steps { t.next(SYSCALL, 0); }
        if at == "stop" {
            pt(SYSCALL, t.pid, 0, SIGSTOP as u64);
            wait(t.pid);
        }
        kill(t.pid, SIGKILL);
        let _ = writeln!(log, "at {at}: {}", status_text(wait(t.pid)));
        let _ = writeln!(log, "then {}", errno(pt(CONT, t.pid, 0, 0)));
    }
    // The call that it stopped before is not made, whether for the tracer or for a filter.
    for filtered in [false, true] {
        let (r, w) = pipe();
        let mut t = Traced::start(O_SECCOMP, || {
            if filtered { install_filter_of(nr::WRITE); }
            sc(nr::WRITE, &[w, c"x".as_ptr() as u64, 1]);
        });
        t.log.clear();
        sc(nr::CLOSE, &[w]);
        for _ in 0..20 {
            pt(if filtered { CONT } else { SYSCALL }, t.pid, 0, 0);
            wait(t.pid);
            if info(t.pid).1[3] == nr::WRITE { break; }
        }
        let _ = write!(log, "{}", info_text(t.pid));
        kill(t.pid, SIGKILL);
        let ended = status_text(wait(t.pid));
        let mut byte = 0u8;
        let _ = writeln!(log, ": {ended}, wrote {}", sc(nr::READ, &[r, &raw mut byte as u64, 1]));
        sc(nr::CLOSE, &[r]);
    }
    // A signal that ends it, with the event of its exit.
    let mut t = Traced::start(O_EXIT, || { kill(getpid(), SIGTERM); });
    t.log.clear();
    t.next(CONT, 0);
    t.next(CONT, SIGTERM);
    t.say(format!("message {:#x}", message(t.pid)));
    t.next(CONT, 0);
    log += &t.log;
    // An injected SIGKILL.
    let mut t = Traced::start(0, || { kill(getpid(), SIGTERM); });
    t.log.clear();
    t.next(CONT, 0);
    t.next(CONT, SIGKILL);
    log += &t.log;
    log
}

static LEADER: AtomicI32 = AtomicI32::new(0);
extern "C" fn exec_here() {
    let arguments = [c"/bin/true".as_ptr(), core::ptr::null()];
    sc(nr::EXECVE, &[arguments[0] as u64, arguments.as_ptr() as u64, &raw const arguments[1] as u64]);
    exit(8);
}
fn exec_in_thread() -> String {
    let mut t = Traced::start(O_CLONE | O_EXEC, || {
        LEADER.store(getpid(), Ordering::Relaxed);
        clone_with(THREAD, stack(), exec_here);
        loop { sleep_ms(1000); }
    });
    let leader = t.pid;
    t.next(CONT, 0);
    let thread = message(leader) as i32;
    t.say(format!("a thread {}", thread > 0 && thread != leader));
    pt(CONT, leader, 0, 0);
    let status = wait(thread);
    t.say(status_text(status));
    pt(CONT, thread, 0, 0);
    // The program goes on under the number of the process.
    let (got, status) = wait_as(-1, WALL);
    t.say(format!("the leader {}", got == i64::from(leader)));
    t.show(status);
    t.say(format!("message is the thread {}", message(leader) == i64::from(thread)));
    t.say(format!("the thread is gone {}", errno(pt(CONT, thread, 0, 0))));
    t.next(CONT, 0);
    t.say(format!("none left {}", errno(wait_as(-1, WALL).0)));
    t.log
}

fn status() -> String {
    let mut log = String::new();
    let mut t = Traced::start(0, || { sleep_ms(100); kill(getpid(), SIGSTOP); });
    t.log.clear();
    let mine = |pid: i32| field(pid, "TracerPid:") == getpid().to_string();
    t.next(SYSCALL, 0);
    let _ = writeln!(log, "in a stop: {}, tracer {}", state(t.pid), mine(t.pid));
    pt(CONT, t.pid, 0, 0);
    sleep_ms(30);
    let _ = writeln!(log, "asleep: {}, tracer {}", state(t.pid), mine(t.pid));
    wait(t.pid);
    pt(CONT, t.pid, 0, SIGSTOP as u64);
    wait(t.pid);
    let _ = writeln!(log, "in a group stop: {}", state(t.pid));
    pt(LISTEN, t.pid, 0, 0);
    let _ = writeln!(log, "listening: {}", state(t.pid));
    pt(INTERRUPT, t.pid, 0, 0);
    wait(t.pid);
    pt(DETACH, t.pid, 0, 0);
    sleep_ms(30);
    let _ = writeln!(log, "left: {}, tracer {}", state(t.pid), field(t.pid, "TracerPid:"));
    kill(t.pid, SIGCONT);
    let _ = writeln!(log, "{}", status_text(wait(t.pid)));
    log
}

/// Take the user and group numbers `real` and `effective`, and no other groups.
fn become_user(user: [u64; 3], group: [u64; 3]) {
    if sc(nr::SETGROUPS, &[0, 0]) != 0 || sc(nr::SETRESGID, &group) != 0 || sc(nr::SETRESUID, &user) != 0 { exit(98); }
}
/// What the user 1000 gets who asks for `pid`: attach, read its memory, and look at its open files.
fn ask_as_user(pid: i32, prepare: fn()) -> String {
    let (r, w) = pipe();
    let word = &WORD as *const AtomicU32 as u64;
    let asker = child(|| {
        become_user([1000; 3], [1000; 3]);
        prepare();
        let mut bytes = [0u8; 4];
        let read = transfer(nr::PROCESS_VM_READV, pid, &mut bytes, &[(word, 4)]);
        let write = transfer(nr::PROCESS_VM_WRITEV, pid, &mut bytes, &[(word, 0)]);
        let _ = write;
        let maps = std::fs::read(format!("/proc/{pid}/maps")).is_ok_and(|text| !text.is_empty());
        let seize = pt(SEIZE, pid, 0, 0);
        let line = format!("read {}, maps {maps}, seize {}", if read == 4 { "ok".into() } else { errno(read) }, plain(seize));
        sc(nr::WRITE, &[w, line.as_ptr() as u64, line.len() as u64]);
    });
    let mut text = [0u8; 200];
    let size = sc(nr::READ, &[r, text.as_mut_ptr() as u64, 200]).max(0) as usize;
    wait(asker);
    sc(nr::CLOSE, &[r]);
    sc(nr::CLOSE, &[w]);
    String::from_utf8_lossy(&text[..size]).into_owned()
}
fn who_may() -> String {
    let mut log = String::new();
    if sc(nr::GETUID, &[]) != 0 { return "needs root".into(); }
    let undumpable = || { sc(nr::PRCTL, &[4, 0, 0, 0, 0]); };
    let programs: &[(&str, &dyn Fn())] = &[
        ("its own", &|| { become_user([1000; 3], [1000; 3]); sc(nr::PRCTL, &[4, 1, 0, 0, 0]); }),
        ("its own that changed its numbers", &|| become_user([1000; 3], [1000; 3])),
        ("its own that lets nobody look", &|| { become_user([1000; 3], [1000; 3]); undumpable(); }),
        ("another user's", &|| { become_user([1001; 3], [1000; 3]); sc(nr::PRCTL, &[4, 1, 0, 0, 0]); }),
        ("another group's", &|| { become_user([1000; 3], [1001; 3]); sc(nr::PRCTL, &[4, 1, 0, 0, 0]); }),
        ("with another effective number", &|| { become_user([1000, 1001, 1000], [1000; 3]); sc(nr::PRCTL, &[4, 1, 0, 0, 0]); }),
        ("with another saved number", &|| { become_user([1000, 1000, 1001], [1000; 3]); sc(nr::PRCTL, &[4, 1, 0, 0, 0]); }),
        ("with another saved group", &|| { become_user([1000; 3], [1000, 1000, 1001]); sc(nr::PRCTL, &[4, 1, 0, 0, 0]); }),
        ("with a capability", &|| {
            // Keep the permitted set over the change of numbers.
            sc(nr::PRCTL, &[8, 1, 0, 0, 0]);
            become_user([1000; 3], [1000; 3]);
            sc(nr::PRCTL, &[4, 1, 0, 0, 0]);
        }),
        ("root's", &|| {}),
    ];
    for (what, prepare) in programs {
        let pid = child(|| { prepare(); sleep_ms(5000); });
        sleep_ms(40);
        let _ = writeln!(log, "{what}: {}", ask_as_user(pid, || ()));
        // root may, in each case.
        let _ = writeln!(log, "  for root: {}", plain(pt(SEIZE, pid, 0, 0)));
        kill(pid, SIGKILL);
        wait(pid);
    }
    // The first process of the system is nobody's to trace but root's.
    let _ = writeln!(log, "init: {}", ask_as_user(1, || ()));
    // Its own effective numbers do not count.
    let pid = child(|| { become_user([1001; 3], [1000; 3]); sc(nr::PRCTL, &[4, 1, 0, 0, 0]); sleep_ms(5000); });
    sleep_ms(40);
    let asker = child(|| {
        become_user([1000, 1001, 1000], [1000; 3]);
        exit(-pt(SEIZE, pid, 0, 0) as u64);
    });
    let _ = writeln!(log, "with that effective number: {}", errno(-i64::from(wait(asker) >> 8)));
    kill(pid, SIGKILL);
    wait(pid);
    // A process that another traces already, and a thread of one's own.
    let pid = child(|| sleep_ms(5000));
    let first = child(|| { seize(pid, 0); sleep_ms(5000); });
    sleep_ms(40);
    let _ = writeln!(log, "traced already: {}", errno(pt(SEIZE, pid, 0, 0)));
    kill(first, SIGKILL);
    wait(first);
    kill(pid, SIGKILL);
    wait(pid);
    let thread = clone_with(THREAD, stack(), sleep_long);
    let _ = writeln!(log, "a thread of its own: {}", errno(pt(SEIZE, thread as i32, 0, 0)));
    log
}
extern "C" fn sleep_long() { sleep_ms(2000); }

/// The program that a copy of this one with the bit is started as. It ends with its effective number, in hundreds.
pub fn set_user_id_program() -> ! {
    let effective = sc(nr::GETEUID, &[]);
    if std::env::args().any(|word| word == "stay") {
        sleep_ms(3000);
    }
    exit(if effective == 0 { 70 } else { 71 })
}

/// A set-user-ID program of root that a user runs: traced, it runs as the user, unless root traces it, and one that
/// runs as root already cannot be traced.
fn set_user_id() -> String {
    let mut log = String::new();
    if sc(nr::GETUID, &[]) != 0 { return "needs root".into(); }
    let dir = std::env::var("PTRACE_CASES_DIR").unwrap_or_else(|_| "/var/lib".into());
    let path = format!("{dir}/ptrace-cases-{}", getpid());
    std::fs::copy("/proc/self/exe", &path).expect("copy this program");
    let file = std::ffi::CString::new(path.clone()).expect("a path");
    assert_eq!(sc(nr::FCHMODAT, &[-100i64 as u64, file.as_ptr() as u64, 0o4755]), 0);
    let exec = |word: &std::ffi::CStr| {
        let arguments = [file.as_ptr(), c"--set-user-id".as_ptr(), word.as_ptr(), core::ptr::null()];
        sc(nr::EXECVE, &[file.as_ptr() as u64, arguments.as_ptr() as u64, &raw const arguments[3] as u64]);
        exit(97)
    };
    let user = || become_user([1000; 3], [1000; 3]);
    let _ = writeln!(log, "untraced: {}", status_text(wait(child(|| { user(); exec(c"end") }))));
    // Traced by the user.
    let tracer = child(|| {
        user();
        let pid = child(|| { pt(TRACEME, 0, 0, 0); exec(c"end") });
        let status = wait(pid);
        if !stopped(status) { exit(1); }
        pt(CONT, pid, 0, 0);
        exit(wait(pid) as u64 >> 8);
    });
    let _ = writeln!(log, "traced by the user: {}", status_text(wait(tracer)));
    // Traced by root.
    let (r, w) = pipe();
    let pid = child(|| { user(); let mut byte = 0u8; sc(nr::READ, &[r, &raw mut byte as u64, 1]); exec(c"end") });
    seize(pid, 0);
    sc(nr::WRITE, &[w, c"x".as_ptr() as u64, 1]);
    let _ = writeln!(log, "traced by root: {}", status_text(wait(pid)));
    // It runs already.
    let pid = child(|| { user(); exec(c"stay") });
    sleep_ms(200);
    let _ = writeln!(log, "one that runs: {}", ask_as_user(pid, || ()));
    kill(pid, SIGKILL);
    wait(pid);
    // The one who has no more rights than it had may still be left, and its next program is a plain one.
    let _ = sc(nr::UNLINKAT, &[-100i64 as u64, file.as_ptr() as u64, 0]);
    let _ = (SINGLESTEP, GETREGS, SETSIGINFO);
    log
}
