//! What pid_namespaces(7) says, asked of the kernel, as text (`ns_cases`). `pid_ns_cases.txt` holds what Linux
//! answered to the same code.
use super::ns::{*, Who::*};

pub const CASES: &[Case] = &[
    ("pid-new", Both, new),
    ("pid-unshare", Both, unshared),
    ("pid-refusals", Both, refusals),
    ("pid-ids", Root, ids_at_each_level),
    ("pid-groups", Root, groups_and_sessions),
    ("pid-first-signals", Root, first_signals),
    ("pid-everyone", Root, everyone),
    ("pid-orphans", Root, orphans),
    ("pid-end", Root, end),
    ("pid-end-by-exec", Root, end_with_threads),
    ("pid-end-kept", Root, end_kept),
    ("pid-end-zombies", Root, end_zombies),
    ("pid-wait", Root, waits),
    ("pid-signal-ids", Root, signal_ids),
    ("pid-sockets", Root, sockets),
    ("pid-locks", Root, locks),
    ("pid-pidfd", Root, pidfds),
    ("pid-trace", Root, trace),
    ("pid-proc", Both, proc_inside),
    ("pid-proc-outside", Root, proc_outside),
    ("pid-proc-memory", Both, proc_memory),
    ("pid-calls", Root, calls),
    ("pid-ipc", Root, ipc),
    ("pid-set-tid", Both, set_tid),
    ("pid-last", Root, last_pid),
    ("pid-join", Root, join),
    ("pid-ioctls", Root, ioctls),
    ("pid-threads", Root, threads),
    ("pid-reboot", Root, reboot),
    ("pid-limit", Root, limit),
    ("pid-reach", Both, reach),
    ("pid-reach-more", Both, reach_more),
    ("pid-sender-numbers", Both, sender_numbers),
];

/// The kinds that a case of `Who::Both` asks for: an ordinary user needs a user namespace too.
fn kinds() -> u64 {
    if three(nr::GETRESUID)[0] == 0 { NEWPID } else { NEWPID | NEWUSER }
}

fn getppid() -> i64 {
    sc(nr::GETPPID, &[])
}

fn kill(pid: i64, signal: u64) -> i64 {
    sc(nr::KILL, &[pid as u64, signal])
}

/// The first process of a new PID namespace runs `f`.
fn first(f: impl FnOnce() -> i32) -> i64 {
    child_with(kinds() | SIGCHLD, f)
}

fn done(pid: i64) {
    let end = wait(pid);
    if end != "exited 0" {
        say!("{end}");
    }
}

fn new() {
    let outer = getpid();
    let up = Pipe::new();
    let pid = first(|| {
        say!("pid {}, tid {}, ppid {}", getpid(), sc(nr::GETTID, &[]), getppid());
        say!("pgid {}, sid {}", r(sc(nr::GETPGID, &[0])), r(sc(nr::GETSID, &[0])));
        for number in 2..4 {
            let pid = child(|| {
                say!("a child: pid {}, ppid {}", getpid(), getppid());
                0
            });
            say!("fork {} {}, {}", pid, pid == number, wait(pid));
        }
        say!("the outer one {}", r(kill(outer, 0)));
        up.put(1);
        0
    });
    up.get();
    say!("outside it is another number {}", pid > 1 && pid != outer);
    say!("{}", wait(pid));
}

fn unshared() {
    let own = getpid();
    let before = link("/proc/self/ns/pid");
    say!("{}", link("/proc/self/ns/pid_for_children") == before);
    say!("unshare {}", r(unshare(kinds())));
    say!("its own number stays {}, and its namespace {}", getpid() == own, link("/proc/self/ns/pid") == before);
    say!("for children {:?}", link("/proc/self/ns/pid_for_children"));
    say!("a thread {}", ok(fork_with(CLONE_VM | CLONE_SIGHAND | CLONE_THREAD)));
    say!("a second time {}", r(unshare(NEWPID)));
    let (stay, told) = (Pipe::new(), Pipe::new());
    let pid = child(|| {
        say!("the first child: pid {}, ppid {}", getpid(), getppid());
        told.put(0);
        stay.get();
        0
    });
    told.get();
    let inner = link("/proc/self/ns/pid_for_children");
    say!("for children another {}, the child's {}", inner != before, inner == link(&format!("/proc/{pid}/ns/pid")));
    say!("a second time {}", r(unshare(NEWPID)));
    let two = child(|| {
        say!("the second: pid {}, ppid {}", getpid(), getppid());
        0
    });
    say!("{}", wait(two));
    stay.put(0);
    say!("{}", wait(pid));
    say!("after the first's end {}", r(fork_with(SIGCHLD)));
}

fn refusals() {
    let kinds = kinds();
    let thread = |flags: u64| {
        let got = fork_with(flags);
        if got == 0 { exit(0) }
        if got > 0 {
            wait(got);
        }
        ok(got)
    };
    say!("without a privilege {}", {
        let pid = child(|| {
            become_user(1000, 1000, &[]);
            say!("unshare {}, clone {}", r(unshare(NEWPID)), thread(NEWPID | SIGCHLD));
            0
        });
        wait(pid)
    });
    say!("CLONE_THREAD {}", thread(kinds | CLONE_THREAD | CLONE_SIGHAND | CLONE_VM));
    say!("CLONE_PARENT {}", thread(kinds | CLONE_PARENT | SIGCHLD));
    let pid = first(|| {
        say!("CLONE_PARENT of the first process {}", thread(CLONE_PARENT | SIGCHLD));
        0
    });
    wait(pid);
}

/// One process in three namespaces.
fn ids_at_each_level() {
    let (go, up) = (Pipe::new(), Pipe::new());
    let main = getpid();
    let mid = first(|| {
        for _ in 0..3 {
            wait(child(|| 0));
        }
        let pid = child_with(NEWPID | SIGCHLD, || {
            wait(child(|| 0));
            let pid = child(|| {
                up.put(getpid());
                go.get();
                0
            });
            up.put(pid);
            wait(pid);
            0
        });
        up.put(1000 + pid);
        wait(pid);
        0
    });
    let mut found = [up.get(), up.get(), up.get()];
    found.sort();
    say!("in the innermost {:?}, the one between {}", &found[..2], found[2] - 1000);
    // The process that waits, as this one can find it.
    let numbers = |pid: i64| -> Vec<i64> {
        status(&pid.to_string(), &["NSpid"]).split(' ').skip(1).map(|n| n.parse().unwrap()).collect()
    };
    let level = numbers(main).len();
    let deepest = children_of(children_of(mid)[0])[0];
    let list = numbers(deepest);
    say!("NSpid of it: {} more than here, {:?}", list.len() - level, &list[level..]);
    say!("the first of them is its number here {}", list[level - 1] == deepest);
    for pid in [mid, children_of(mid)[0], deepest] {
        let lists: Vec<_> = ["NStgid", "NSpgid", "NSsid"]
            .map(|name| status(&pid.to_string(), &[name]).split(' ').skip(1 + level).collect::<Vec<_>>().join(" "))
            .into();
        say!("{lists:?}");
    }
    go.put(0);
    say!("{}", wait(mid));
}

/// The processes whose parent is `parent`, by /proc.
fn children_of(parent: i64) -> Vec<i64> {
    let mut found: Vec<i64> = std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|pid| status(&format!("{pid}"), &["PPid"]) == format!("PPid {parent}"))
        .collect();
    found.sort();
    found
}

fn groups_and_sessions() {
    let pid = first(|| {
        say!("at first: pgid {}, sid {}", r(sc(nr::GETPGID, &[0])), r(sc(nr::GETSID, &[0])));
        let pid = child(|| {
            sleep_ms(10_000);
            0
        });
        say!("a child's {} {}", r(sc(nr::GETPGID, &[pid as u64])), r(sc(nr::GETSID, &[pid as u64])));
        say!("setpgid of it {}, {}", r(sc(nr::SETPGID, &[pid as u64, 0])), r(sc(nr::GETPGID, &[pid as u64])));
        say!("setpgid to 50 {}", r(sc(nr::SETPGID, &[pid as u64, 50])));
        say!("setsid {}, {} {}", r(sc(nr::SETSID, &[])), r(sc(nr::GETPGID, &[0])), r(sc(nr::GETSID, &[0])));
        say!("the group {}, {}", r(kill(-pid, SIGTERM)), wait(pid));
        let pid = child(|| {
            say!("a child of it: pgid {}, sid {}", r(sc(nr::GETPGID, &[0])), r(sc(nr::GETSID, &[0])));
            say!("{}", status("self", &["PPid"]).starts_with("PPid"));
            0
        });
        wait(pid);
        say!("no such group {}", r(kill(-40, 0)));
        0
    });
    done(pid);
}

static HANDLED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

extern "C" fn handler(_signal: i32) {
    HANDLED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(".globl ns_cases_restorer", "ns_cases_restorer:", "mov eax, 15", "syscall");

/// rt_sigaction with the kernel's structure.
fn on_signal(signal: u64, handler: u64) {
    #[cfg(target_arch = "aarch64")]
    let action = [handler, 0, 0, 0];
    #[cfg(target_arch = "x86_64")]
    let action = {
        extern "C" { fn ns_cases_restorer(); }
        [handler, 0x0400_0000, ns_cases_restorer as *const () as u64, 0]
    };
    sc(nr::RT_SIGACTION, &[signal, action.as_ptr() as u64, 0, 8]);
}

/// The signals of the first process of a namespace.
fn first_signals() {
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = first(|| {
        for (name, signal) in [("SIGTERM", SIGTERM), ("SIGKILL", SIGKILL), ("SIGSTOP", SIGSTOP), ("SIGSEGV", 11)] {
            say!("{name} to itself {}", r(kill(1, signal)));
        }
        let pid = child(|| {
            say!("from a child {} {} {}", r(kill(1, SIGTERM)), r(kill(1, SIGKILL)), r(kill(1, SIGSTOP)));
            0
        });
        wait(pid);
        on_signal(SIGUSR1, handler as *const () as u64);
        say!("one it handles {}, {} times", r(kill(1, SIGUSR1)), HANDLED.load(std::sync::atomic::Ordering::SeqCst));
        up.put(0);
        go.get();
        say!("after SIGTERM from outside");
        up.put(0);
        go.get();
        say!("handled {} times", HANDLED.load(std::sync::atomic::Ordering::SeqCst));
        up.put(0);
        loop {
            sleep_ms(1000);
        }
    });
    up.get();
    say!("SIGTERM from outside {}", r(kill(pid, SIGTERM)));
    sleep_ms(20);
    go.put(0);
    up.get();
    say!("SIGUSR1 from outside {}", r(kill(pid, SIGUSR1)));
    go.put(0);
    up.get();
    say!("SIGSTOP from outside {}", r(kill(pid, SIGSTOP)));
    let mut status = 0i32;
    sc(nr::WAIT4, &[pid as u64, &raw mut status as u64, 2, 0]);
    say!("{}", ended(status));
    say!("SIGKILL from outside {}, {}", r(kill(pid, SIGKILL)), wait(pid));
    // One that a fault raises ends it.
    let pid = first(|| {
        // SAFETY: the write is meant to fail.
        unsafe { std::ptr::write_volatile(8 as *mut u8, 1) };
        0
    });
    say!("a fault: {}", wait(pid));
    let pid = first(|| {
        sc(nr::RT_SIGPROCMASK, &[0, &(1u64 << (SIGTERM - 1)) as *const u64 as u64, 0, 8]);
        kill(1, SIGTERM);
        let set = 1u64 << (SIGTERM - 1);
        let mut info = [0u32; 32];
        let got = sc(nr::RT_SIGTIMEDWAIT, &[&raw const set as u64, info.as_mut_ptr() as u64, [0u64, 0].as_ptr() as u64, 8]);
        say!("one that it blocks can be waited for {}", r(got));
        0
    });
    done(pid);
}

/// kill(-1) and numbers that are not there.
fn everyone() {
    let stay = child(|| {
        sleep_ms(20_000);
        0
    });
    let pid = first(|| {
        let children: Vec<i64> = (0..3)
            .map(|_| {
                child(|| {
                    sleep_ms(20_000);
                    0
                })
            })
            .collect();
        say!("kill(-1) {}", r(kill(-1, SIGTERM)));
        for pid in children {
            say!("{pid} {}", wait(pid));
        }
        say!("kill(-1) alone {}", r(kill(-1, SIGTERM)));
        say!("kill(0) {}", r(kill(0, 0)));
        say!("kill(77) {}, tkill(77) {}, tgkill {}", r(kill(77, 0)), r(sc(nr::TKILL, &[77, 0])), r(sc(nr::TGKILL, &[1, 77, 0])));
        say!("tkill(1) {}, tgkill(1, 1) {}", r(sc(nr::TKILL, &[1, 0])), r(sc(nr::TGKILL, &[1, 1, 0])));
        0
    });
    done(pid);
    say!("one outside lives {}", r(kill(stay, 0)));
    kill(stay, SIGKILL);
    wait(stay);
}

fn orphans() {
    let pid = first(|| {
        let (up, go) = (Pipe::new(), Pipe::new());
        let parent = child(|| {
            child(|| {
                up.put(getppid());
                go.get();
                say!("an orphan's parent is {}", getppid());
                5
            });
            up.get();
            0
        });
        say!("its parent {}", wait(parent));
        go.put(0);
        let mut status = 0i32;
        let got = sc(nr::WAIT4, &[u64::MAX, &raw mut status as u64, 0, 0]);
        say!("the first reaps {got}: {}", ended(status));
        // One in between adopts.
        let parent = child(|| {
            sc(nr::PRCTL, &[36, 1]);
            let middle = child(|| {
                child(|| {
                    sleep_ms(30);
                    say!("a subreaper's {}", getppid());
                    0
                });
                0
            });
            wait(middle);
            let mut status = 0i32;
            say!("reaped {}", sc(nr::WAIT4, &[u64::MAX, &raw mut status as u64, 0, 0]));
            0
        });
        say!("{parent} {}", wait(parent));
        0
    });
    done(pid);
    // One that joined from outside goes to the outer parent's namespace.
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = first(|| {
        up.put(0);
        go.get();
        let mut status = 0i32;
        say!("the first waits {}", r(sc(nr::WAIT4, &[u64::MAX, &raw mut status as u64, 0, 0])));
        0
    });
    up.get();
    let joiner = child(|| {
        let fd = open(&format!("/proc/{pid}/ns/pid"), O_RDONLY);
        say!("setns {}", r(sc(nr::SETNS, &[fd as u64, NEWPID])));
        let inside = child(|| {
            say!("one that came in: pid {}, ppid {}", getpid(), getppid());
            up.put(0);
            sleep_ms(30);
            say!("after its parent's end: ppid {}", getppid());
            0
        });
        up.get();
        let _ = inside;
        0
    });
    say!("{}", wait(joiner));
    go.put(0);
    done(pid);
}

/// The end of the first process ends all.
fn end() {
    let up = Pipe::new();
    let pid = first(|| {
        for _ in 0..3 {
            child(|| {
                up.put(getpid());
                sleep_ms(20_000);
                0
            });
        }
        child_with(NEWPID | SIGCHLD, || {
            child(|| {
                up.put(getpid());
                sleep_ms(20_000);
                0
            });
            sleep_ms(20_000);
            0
        });
        for _ in 0..4 {
            up.get();
        }
        up.only_read();
        7
    });
    let ns = open(&format!("/proc/{pid}/ns/pid"), O_RDONLY);
    say!("{}", wait(pid));
    // No writer is left when each has ended.
    up.only_read();
    say!("everyone has ended {}", up.get() == i64::MIN);
    let joiner = child(|| {
        say!("setns to it {}, fork {}", r(sc(nr::SETNS, &[ns as u64, 0])), r(fork_with(SIGCHLD)));
        0
    });
    wait(joiner);
}

/// The first process ends while a child of it is a zombie, and with a second thread.
fn end_with_threads() {
    let pid = first(|| {
        second_thread();
        child(|| 3);
        sleep_ms(20);
        8
    });
    say!("{}", wait(pid));
    let pid = first(|| {
        let path = c("/proc/self/exe");
        let argv = [path.as_ptr() as u64, c(PID_SHOW).into_raw() as u64, 0];
        second_thread();
        sc(nr::EXECVE, &[path.as_ptr() as u64, argv.as_ptr() as u64, [0u64].as_ptr() as u64]) as i32
    });
    say!("{}", wait(pid));
}

/// Whether the first process, which has ended, can be waited for, and whether its pidfd says so.
fn waited_for(first: i64, pidfd: i64) -> (i64, i64) {
    let (mut poll, time) = ([pidfd as u32, 1], [0u64, 50_000_000]);
    let readable = sc(nr::PPOLL, &[poll.as_mut_ptr() as u64, 1, time.as_ptr() as u64, 0, 0]);
    (sc(nr::WAITID, &[1, first as u64, 0, 5 | 0x0100_0000, 0]), readable)
}

/// Who has ended, but has not been waited for, keeps the end of the first process back, whoever keeps it.
fn end_kept() {
    let go = Pipe::new();
    say!("{}", wait(child(|| {
        unshare(NEWPID);
        let pid = child(|| {
            go.get();
            7
        });
        let member = child(|| 3);
        let pidfd = sc(PIDFD_OPEN, &[pid as u64, 0]);
        go.put(0);
        say!("a child from outside: {:?}", waited_for(pid, pidfd));
        say!("{}, {}", wait(member), wait(pid));
        0
    })));
    let up = Pipe::new();
    let pid = first(|| {
        child(|| {
            up.put(0);
            sleep_ms(20_000);
            0
        });
        go.get();
        7
    });
    up.get();
    let member = children_of(pid)[0];
    let pidfd = sc(PIDFD_OPEN, &[pid as u64, 0]);
    say!("PTRACE_SEIZE {}", r(sc(nr::PTRACE, &[0x4206, member as u64, 0, 0])));
    go.put(0);
    say!("a tracee: {:?}", waited_for(pid, pidfd));
    say!("{}, {}", wait(member), wait(pid));
}

/// The processes that have ended, and whose parent is not there.
fn left() -> Vec<i64> {
    let field = |pid: i64, name: &str| status(&pid.to_string(), &[name]);
    let mut found = numbers();
    found.retain(|&pid| {
        let parent = field(pid, "PPid").trim_start_matches("PPid ").to_string();
        field(pid, "State").starts_with("State Z") && read(&format!("/proc/{parent}/stat")) == "ENOENT"
    });
    found
}

/// However a namespace ends, its first process takes everybody along.
fn end_zombies() {
    let before = left();
    let new = |f: fn() -> i32| child_with(NEWPID | SIGCHLD, f);
    let ends: [(&str, fn() -> i32); 4] = [
        ("a second thread, and an ended child", || {
            second_thread();
            child(|| 3);
            sleep_ms(2);
            8
        }),
        ("a namespace inside, and running children", || {
            child_with(NEWPID | SIGCHLD, || {
                child(|| 3);
                child(|| {
                    sleep_ms(20_000);
                    0
                });
                sleep_ms(20_000);
                0
            });
            sleep_ms(2);
            8
        }),
        ("a second thread that runs a program", || {
            child(|| 3);
            let run = || {
                let path = c("/proc/self/exe");
                let argv = [path.as_ptr() as u64, c(PID_ENDS).into_raw() as u64, 0];
                sc(nr::EXECVE, &[path.as_ptr() as u64, argv.as_ptr() as u64, [0u64].as_ptr() as u64]) as i32
            };
            std::thread::spawn(run).join().unwrap()
        }),
        ("a signal from above", || {
            second_thread();
            child(|| 3);
            sleep_ms(20_000);
            0
        }),
    ];
    for (index, (how, run)) in ends.into_iter().enumerate() {
        let mut answers: Vec<String> = (0..40)
            .map(|_| {
                let pid = new(run);
                if index == 3 {
                    sleep_ms(4);
                    kill(pid, SIGKILL);
                }
                wait(pid)
            })
            .collect();
        answers.dedup();
        say!("{how}: {answers:?}");
    }
    // Another program's child may be seen here between its parent's end and its own.
    let mut after = left();
    for _ in 0..50 {
        after.retain(|pid| !before.contains(pid));
        if after.is_empty() {
            break;
        }
        sleep_ms(20);
        let now = left();
        after.retain(|pid| now.contains(pid));
    }
    say!("ended processes left without a parent: {}", after.len());
}

/// The argument for which a program ends at once.
pub const PID_ENDS: &str = "--end-pid";

pub const PID_SHOW: &str = "--show-pid";

pub fn shown() -> String {
    format!("a program: pid {}, tid {}, ppid {}", getpid(), sc(nr::GETTID, &[]), getppid())
}

fn waits() {
    let pid = first(|| {
        let pid = child(|| 4);
        let mut info = [0u32; 32];
        let got = sc(nr::WAITID, &[1, pid as u64, info.as_mut_ptr() as u64, 4 | 0x0100_0000, 0]);
        say!("waitid(P_PID) {}: si_pid {}", r(got), info[3]);
        say!("wait4(1) {}, wait4(40) {}", r(sc(nr::WAIT4, &[1, 0, 0, 0])), r(sc(nr::WAIT4, &[40, 0, 0, 0])));
        let pid2 = child(|| {
            sc(nr::SETPGID, &[0, 0]);
            6
        });
        sleep_ms(20);
        let got = sc(nr::WAITID, &[2, pid2 as u64, info.as_mut_ptr() as u64, 4, 0]);
        say!("waitid(P_PGID) {}: si_pid {}", r(got), info[3]);
        say!("wait4(0) {}", sc(nr::WAIT4, &[0, 0, 0, 0]));
        say!("wait4(-1) {}", r(sc(nr::WAIT4, &[u64::MAX, 0, 0, 0])));
        0
    });
    // From outside, by the outer number.
    let mut info = [0u32; 32];
    let got = sc(nr::WAITID, &[0, 0, info.as_mut_ptr() as u64, 4 | 0x0100_0000, 0]);
    say!("outside {}: the number is the one that clone gave {}", r(got), i64::from(info[3]) == pid);
    done(pid);
}

/// Wait for `signal`, which is blocked: si_code and si_pid.
fn taken(signal: u64) -> (i32, i64) {
    let set = 1u64 << (signal - 1);
    let mut info = [0u32; 32];
    let time = [5u64, 0];
    let got = sc(nr::RT_SIGTIMEDWAIT, &[&raw const set as u64, info.as_mut_ptr() as u64, time.as_ptr() as u64, 8]);
    (if got < 0 { got as i32 * 1000 } else { info[2] as i32 }, info[4].into())
}

fn block(signal: u64) {
    let set = 1u64 << (signal - 1);
    sc(nr::RT_SIGPROCMASK, &[0, &raw const set as u64, 0, 8]);
}

fn signal_ids() {
    block(SIGUSR1);
    block(SIGCHLD);
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = first(|| {
        up.put(0);
        say!("from outside {:?}", taken(SIGUSR1));
        let pid = child(|| r(kill(1, SIGUSR1)).parse().unwrap_or(1));
        say!("from a child {:?}, its end {:?} {}", taken(SIGUSR1), taken(SIGCHLD), wait(pid));
        kill(1, SIGUSR1);
        say!("from itself {:?}", taken(SIGUSR1));
        // rt_sigqueueinfo with a number of its own choice.
        let mut info = [0u32; 32];
        (info[0], info[2], info[4], info[5]) = (10, -1i32 as u32, 1, 0);
        say!("queued {}, {:?}", r(sc(nr::RT_SIGQUEUEINFO, &[1, SIGUSR1, info.as_ptr() as u64])), taken(SIGUSR1));
        let pid = child(|| {
            sc(nr::PRCTL, &[1, SIGUSR1]);
            let middle = child(|| {
                sc(nr::PRCTL, &[1, SIGUSR1]);
                up.put(0);
                say!("its parent's end {:?}", taken(SIGUSR1));
                0
            });
            up.get();
            let _ = middle;
            0
        });
        wait(pid);
        sc(nr::WAIT4, &[u64::MAX, 0, 0, 0]);
        go.get();
        0
    });
    up.get();
    kill(pid, SIGUSR1);
    go.put(0);
    let (code, from) = taken(SIGCHLD);
    say!("outside, the first's end: {code} {}", from == pid);
    done(pid);
}

fn sockets() {
    let mut pair = [0i32; 2];
    sc(nr::SOCKETPAIR, &[1, 2, 0, pair.as_mut_ptr() as u64]);
    let one = 1u32;
    for fd in pair {
        sc(nr::SETSOCKOPT, &[fd as u64, 1, 16, &raw const one as u64, 4]);
    }
    let main = getpid();
    let peer = |fd: i32| {
        let (mut found, mut len) = ([0u32; 3], 12u32);
        sc(nr::GETSOCKOPT, &[fd as u64, 1, 17, found.as_mut_ptr() as u64, &raw mut len as u64]);
        i64::from(found[0])
    };
    send(pair[0], None);
    let up = Pipe::new();
    let pid = first(|| {
        say!("inside: the peer {}", peer(pair[1]));
        say!("inside: from outside {}", receive(pair[1]).1);
        send(pair[1], None);
        say!("as itself {}", send(pair[1], Some([1, 0, 0])));
        say!("as 40 {}", send(pair[1], Some([40, 0, 0])));
        wait(child(|| {
            send(pair[1], None);
            0
        }));
        let mut own = [0i32; 2];
        sc(nr::SOCKETPAIR, &[1, 2, 0, own.as_mut_ptr() as u64]);
        say!("its own pair {}", peer(own[0]));
        up.put(0);
        0
    });
    up.get();
    say!("outside: the peer {}", peer(pair[0]) == main);
    say!("from the first {}", receive(pair[0]).0 == pid);
    say!("from the first {}", receive(pair[0]).0 == pid);
    let (from, _) = receive(pair[0]);
    say!("from its child {}", from > 1 && from != pid && from != main);
    done(pid);
}

#[repr(C)]
struct Message {
    name: u64,
    name_len: u32,
    iov: *const [u64; 2],
    iov_len: u64,
    control: *mut u64,
    control_len: u64,
    flags: u32,
}

fn send(fd: i32, ids: Option<[u32; 3]>) -> String {
    let byte = *b"b";
    let iov = [byte.as_ptr() as u64, 1];
    let mut control = [0u64; 4];
    if let Some([pid, uid, gid]) = ids {
        control = [28, 1 | 2 << 32, u64::from(pid) | u64::from(uid) << 32, u64::from(gid)];
    }
    let (at, len) = if ids.is_some() { (control.as_mut_ptr(), 32) } else { (std::ptr::null_mut(), 0) };
    let message = Message { name: 0, name_len: 0, iov: &iov, iov_len: 1, control: at, control_len: len, flags: 0 };
    r(sc(nr::SENDMSG, &[fd as u64, &raw const message as u64, 0]))
}

/// The process of the next message's SCM_CREDENTIALS, and its user.
fn receive(fd: i32) -> (i64, u32) {
    let mut bytes = [0u8; 16];
    let iov = [bytes.as_mut_ptr() as u64, 16];
    let mut control = [0u64; 8];
    let mut message =
        Message { name: 0, name_len: 0, iov: &iov, iov_len: 1, control: control.as_mut_ptr(), control_len: 64, flags: 0 };
    for _ in 0..500 {
        if sc(nr::RECVMSG, &[fd as u64, &raw mut message as u64, 0x40]) != -11 {
            break;
        }
        sleep_ms(10);
    }
    (i64::from(control[2] as u32), (control[2] >> 32) as u32)
}

/// struct flock, as fcntl(2) has it on 64-bit processors: F_GETLK, and F_GETOWN.
fn locks() {
    let path = format!("/tmp/ns-cases-lock-{}", getpid());
    let fd = open(&path, O_RDWR | O_CREAT);
    // l_type and l_whence, l_start, l_len, l_pid
    let lock = |kind: u64| [kind, 0, 0, 0u64];
    say!("lock {}", r(sc(nr::FCNTL, &[fd as u64, 6, lock(1).as_ptr() as u64])));
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = first(|| {
        let mut asked = lock(1);
        sc(nr::FCNTL, &[fd as u64, 5, asked.as_mut_ptr() as u64]);
        say!("inside: held by {}", asked[3] as i32);
        let _ = std::fs::write(format!("{path}-2"), "");
        let other = open(&format!("{path}-2"), O_RDWR);
        sc(nr::FCNTL, &[other as u64, 6, lock(1).as_ptr() as u64]);
        wait(child(|| {
            let mut asked = lock(1);
            sc(nr::FCNTL, &[other as u64, 5, asked.as_mut_ptr() as u64]);
            say!("inside: its parent's by {}", asked[3] as i32);
            0
        }));
        let socket = sc(nr::SOCKET, &[1, 1, 0]) as u64;
        say!("F_SETOWN to 1 {}, F_GETOWN {}", r(sc(nr::FCNTL, &[socket, 8, 1])), r(sc(nr::FCNTL, &[socket, 9])));
        say!("F_SETOWN to 40 {}", r(sc(nr::FCNTL, &[socket, 8, 40])));
        up.put(0);
        go.get();
        0
    });
    up.get();
    let other = open(&format!("{path}-2"), O_RDWR);
    let mut asked = lock(1);
    sc(nr::FCNTL, &[other as u64, 5, asked.as_mut_ptr() as u64]);
    say!("outside: held by the first {}", asked[3] as i64 == pid);
    go.put(0);
    done(pid);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(format!("{path}-2"));
}

/// The lines Pid and NSpid of a pidfd's fdinfo.
fn fdinfo(fd: i64) -> Vec<String> {
    read(&format!("/proc/self/fdinfo/{fd}"))
        .lines()
        .filter(|line| line.starts_with("Pid:") || line.starts_with("NSpid:"))
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect()
}

fn pidfds() {
    let (go, up) = (Pipe::new(), Pipe::new());
    let main = sc(PIDFD_OPEN, &[getpid() as u64, 0]);
    let pid = first(|| {
        say!("pidfd_open of 1 {}, of 40 {}", ok(sc(PIDFD_OPEN, &[1, 0])), r(sc(PIDFD_OPEN, &[40, 0])));
        say!("signal outside by a pidfd {}", r(sc(PIDFD_SEND_SIGNAL, &[main as u64, 0, 0, 0])));
        let mut fd = 0i32;
        let child = fork_with_pidfd(&mut fd);
        say!("a child's by its pidfd {}", r(sc(PIDFD_SEND_SIGNAL, &[fd as u64, SIGKILL, 0, 0])));
        say!("{child} {}", wait(child));
        mount_proc();
        say!("inside: {:?}, outside: {:?}", fdinfo(sc(PIDFD_OPEN, &[1, 0])), fdinfo(main));
        up.put(0);
        go.get();
        0
    });
    up.get();
    let fd = sc(PIDFD_OPEN, &[pid as u64, 0]);
    let lines = fdinfo(fd);
    say!("outside: {} {}", lines[0] == format!("Pid: {pid}"), lines[1].ends_with(" 1"));
    say!("signal by a pidfd {}", r(sc(PIDFD_SEND_SIGNAL, &[fd as u64, 0, 0, 0])));
    go.put(0);
    done(pid);
}

fn fork_with_pidfd(fd: &mut i32) -> i64 {
    match sc(nr::CLONE, &[CLONE_PIDFD | SIGCHLD, 0, fd as *mut i32 as u64, 0, 0]) {
        0 => {
            sleep_ms(20_000);
            exit(0)
        }
        pid => pid,
    }
}

/// A mount namespace of its own whose /proc is this PID namespace's.
fn mount_proc() -> String {
    let made = unshare(NEWNS);
    if made != 0 {
        return r(made);
    }
    let [none, root, proc] = ["none", "/", "/proc"].map(c);
    sc(nr::MOUNT, &[none.as_ptr() as u64, root.as_ptr() as u64, 0, 0x4_4000, 0]);
    r(sc(nr::MOUNT, &[none.as_ptr() as u64, proc.as_ptr() as u64, c("proc").as_ptr() as u64, 0xe, 0]))
}

fn trace() {
    let pid = first(|| {
        let pid = child(|| {
            sc(nr::PTRACE, &[0, 0, 0, 0]);
            kill(getpid(), SIGSTOP);
            let pid = child(|| 0);
            wait(pid);
            0
        });
        let mut status = 0i32;
        say!("a tracee {} {}", sc(nr::WAIT4, &[pid as u64, &raw mut status as u64, 0, 0]), ended(status));
        say!("TracerPid {}", {
            mount_proc();
            self::status(&pid.to_string(), &["TracerPid"])
        });
        // PTRACE_O_TRACEFORK, and the message of its event.
        sc(nr::PTRACE, &[0x4200, pid as u64, 0, 2]);
        sc(nr::PTRACE, &[7, pid as u64, 0, 0]);
        let got = sc(nr::WAIT4, &[pid as u64, &raw mut status as u64, 0, 0]);
        let mut message = 0u64;
        say!("event {} {:x}, message {} {message}", got, status >> 8, r(sc(nr::PTRACE, &[0x4201, pid as u64, 0, &raw mut message as u64])));
        sc(nr::PTRACE, &[17, pid as u64, 0, 0]);
        say!("PTRACE_SEIZE of 40 {}", r(sc(nr::PTRACE, &[0x4206, 40, 0, 0])));
        let new = sc(nr::WAIT4, &[u64::MAX, &raw mut status as u64, 0x4000_0000, 0]);
        say!("the new one {new} {}", ended(status));
        sc(nr::PTRACE, &[17, new as u64, 0, 0]);
        say!("{}", wait(pid));
        0
    });
    done(pid);
}

/// The names in /proc that are numbers.
fn numbers() -> Vec<i64> {
    let mut all: Vec<i64> = std::fs::read_dir("/proc")
        .map(|dir| dir.filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok()).collect())
        .unwrap_or_default();
    all.sort();
    all
}

fn proc_inside() {
    // The runner may have a terminal, which stat would name.
    sc(nr::SETSID, &[]);
    let outer = getpid();
    let pid = first(|| {
        say!("the outer /proc has more than its own {}, and its number there {}", numbers().len() > 1, link("/proc/self") != "1");
        say!("mount {}", mount_proc());
        say!("{:?}, self {}, thread-self {}", numbers(), link("/proc/self"), link("/proc/thread-self"));
        let stay = child(|| {
            sleep_ms(20_000);
            0
        });
        say!("{:?}, task of 2 {}", numbers(), std::fs::read_dir("/proc/2/task").unwrap().count());
        say!("{}", status("self", &["Tgid", "Pid", "PPid", "NStgid", "NSpid", "NSpgid", "NSsid"]));
        say!("{}", status("2", &["Tgid", "Pid", "PPid", "NStgid", "NSpid", "NSpgid", "NSsid"]));
        say!("the outer one's {}", ok(open(&format!("/proc/{}/status", outer.max(100)), O_RDONLY)));
        let stat = read("/proc/2/stat");
        let fields: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
        say!("stat {} {:?}", stat.split(' ').next().unwrap(), &fields[1..6]);
        say!("children {:?}", read("/proc/1/task/1/children"));
        say!("loadavg ends in {}", read("/proc/loadavg").trim().rsplit(' ').next().unwrap());
        say!("the ns links {} {}", link("/proc/1/ns/pid") == link("/proc/2/ns/pid"), link("/proc/1/ns/pid") == link("/proc/1/ns/pid_for_children"));
        // A second proc on the same namespace, and one that a child of another level mounts.
        let inner = child_with(NEWPID | SIGCHLD, || {
            say!("one below: {:?} self {}, mount {}", numbers(), link("/proc/self"), mount_proc());
            say!("{:?} {}", numbers(), status("self", &["PPid", "NSpid"]));
            0
        });
        done(inner);
        say!("kill {}, {}", r(kill(stay, SIGKILL)), wait(stay));
        say!("{:?}", numbers());
        0
    });
    done(pid);
}

/// What the outer /proc says of the processes inside, and a /proc that outlives its namespace.
fn proc_outside() {
    let (go, up) = (Pipe::new(), Pipe::new());
    let main = getpid();
    let pid = first(|| {
        mount_proc();
        up.put(0);
        go.get();
        0
    });
    up.get();
    let level = status("self", &["NSpid"]).split(' ').count();
    let show = |name: &str| status(&pid.to_string(), &[name]).split(' ').skip(level).collect::<Vec<_>>().join(" ");
    say!("NSpid {}, NStgid {}, PPid is this one {}", show("NSpid"), show("NStgid"), status(&pid.to_string(), &["PPid"]) == format!("PPid {main}"));
    // Its own proc, seen by a process that is not of its namespace.
    let root = format!("/proc/{pid}/root/proc");
    say!("its proc from here: self {}, 1 {}", link(&format!("{root}/self")), ok(open(&format!("{root}/1/status"), O_RDONLY)));
    let dir = open(&root, O_RDONLY);
    go.put(0);
    done(pid);
    let mut left = [0u8; 64];
    say!("after its end {}", ok(sc(nr::READLINKAT, &[dir as u64, c("self").as_ptr() as u64, left.as_mut_ptr() as u64, 64])));
    say!("1 {}", ok(sc(nr::OPENAT, &[dir as u64, c("1/status").as_ptr() as u64, O_RDONLY, 0])));
}

/// A process of the outer namespace, by a number that only the outer /proc has for it, in a /proc of the inner one: no
/// file, folder, or link of it is there. Then one that is inside, whose memory is read and written.
fn proc_memory() {
    const O_PATH: u64 = 0o10_000_000;
    let word = Box::into_raw(Box::new(0x1111_2222u32));
    // One of this user's own, in the same state as the one inside, so nothing but its number stands against it.
    let mut outer = child(|| { sleep_ms(20_000); 0 });
    while outer < 100 {
        // Too low a number may be one of the inner ones too.
        kill(outer, SIGKILL);
        wait(outer);
        outer = child(|| { sleep_ms(20_000); 0 });
    }
    let read_word = |file: i64| {
        let mut got = 0u32;
        let result = sc(nr::PREAD, &[file as u64, &raw mut got as u64, 4, word as u64]);
        format!("{} {got:x}", r(result))
    };
    say!("outside {} {}", ok(open(&format!("/proc/{outer}/mem"), O_RDWR)), read_word(open(&format!("/proc/{outer}/mem"), O_RDONLY)));
    let pid = first(|| {
        say!("mount {}", mount_proc());
        let all = |base: String, names: &[&str]| {
            let each: Vec<String> = names.iter().map(|name| format!("{name} {}", ok(open(&format!("{base}/{name}"), O_RDONLY)))).collect();
            each.join(", ")
        };
        for (what, flags) in [("read", O_RDONLY), ("write", O_WRONLY), ("both", O_RDWR), ("path", O_PATH)] {
            say!("mem to {what}: {}, by its thread {}", ok(open(&format!("/proc/{outer}/mem"), flags)),
                ok(open(&format!("/proc/{outer}/task/{outer}/mem"), flags)));
        }
        const FILES: &[&str] = &["", "status", "stat", "maps", "cmdline", "environ", "auxv", "exe", "cwd", "root", "fd", "fdinfo", "fd/0", "ns/pid", "task", "comm"];
        say!("{}", all(format!("/proc/{outer}"), FILES));
        say!("in task {}", all(format!("/proc/{outer}/task/{outer}"), FILES));
        say!("by way of the first one's {}", all(format!("/proc/1/task/{outer}"), &["", "mem", "status"]));
        say!("links {} {} {}", link(&format!("/proc/{outer}/exe")), link(&format!("/proc/{outer}/cwd")), link(&format!("/proc/{outer}/ns/pid")));
        let dir = open("/proc", O_RDONLY);
        say!("from its folder {}", ok(sc(nr::OPENAT, &[dir as u64, c(&format!("{outer}/mem")).as_ptr() as u64, O_RDWR, 0])));
        // One that is inside, by its number here.
        let inside = child(|| { sleep_ms(20_000); 0 });
        let file = open(&format!("/proc/{inside}/mem"), O_RDWR);
        say!("inside {} {}", inside, read_word(file));
        let value = 0x3333_4444u32;
        say!("write {}, then {}", r(sc(nr::PWRITE, &[file as u64, &raw const value as u64, 4, word as u64])), read_word(file));
        say!("by its thread {}", read_word(open(&format!("/proc/{inside}/task/{inside}/mem"), O_RDONLY)));
        say!("its files {}", all(format!("/proc/{inside}"), &FILES[..12]));
        // What a descriptor of its folder is called.
        for path in [format!("/proc/{inside}"), format!("/proc/{inside}/task/{inside}"), format!("/proc/{inside}/fd")] {
            let folder = open(&path, O_RDONLY);
            say!("the folder {}", link(&format!("/proc/self/fd/{folder}")));
        }
        kill(inside, SIGKILL);
        say!("{}", wait(inside));
        0
    });
    done(pid);
    kill(outer, SIGKILL);
    wait(outer);
}

/// The other calls that take or give a number.
fn calls() {
    let main = getpid();
    let pid = first(|| {
        let pid = child(|| {
            sleep_ms(20_000);
            0
        }) as u64;
        let mut limit = [0u64; 2];
        let at = limit.as_mut_ptr() as u64;
        say!("prlimit {}, of the outer {}", r(sc(nr::PRLIMIT64, &[pid, 7, 0, at])), r(sc(nr::PRLIMIT64, &[main.max(100) as u64, 7, 0, at])));
        say!("getpriority {}, setpriority {}, then {}", r(sc(nr::GETPRIORITY, &[0, pid])), r(sc(nr::SETPRIORITY, &[0, pid, 3])),
            r(sc(nr::GETPRIORITY, &[0, pid])));
        say!("sched_getscheduler {}, of 40 {}", r(sc(nr::SCHED_GETSCHEDULER, &[pid])), r(sc(nr::SCHED_GETSCHEDULER, &[40])));
        let mut cpus = [0u64; 16];
        say!("sched_getaffinity {}", ok(sc(nr::SCHED_GETAFFINITY, &[pid, 128, cpus.as_mut_ptr() as u64])));
        let mut sets = [0u32; 6];
        let head = |pid: u32| [0x2008_0522u32, pid];
        say!("capget {}, of 40 {}", r(sc(nr::CAPGET, &[head(pid as u32).as_ptr() as u64, sets.as_mut_ptr() as u64])),
            r(sc(nr::CAPGET, &[head(40).as_ptr() as u64, sets.as_mut_ptr() as u64])));
        say!("the group's priority {}", ok(sc(nr::SETPRIORITY, &[1, 0, 0])));
        kill(pid as i64, SIGKILL);
        say!("{}", wait(pid as i64));
        0
    });
    done(pid);
}

/// The numbers that a queue, a segment, and a set keep.
fn ipc() {
    let queue = sc(nr::MSGGET, &[0, 0o1600]);
    let segment = sc(nr::SHMGET, &[0, 4096, 0o1600]);
    let set = sc(nr::SEMGET, &[0, 1, 0o1600]);
    let last = |what: &str| {
        let mut ds = [0u32; 64];
        sc(nr::MSGCTL, &[queue as u64, 2, ds.as_mut_ptr() as u64]);
        // struct msqid64_ds: msg_lspid; struct shmid64_ds: shm_cpid and shm_lpid.
        let sender = ds[24];
        let mut ds = [0u32; 64];
        sc(nr::SHMCTL, &[segment as u64, 2, ds.as_mut_ptr() as u64]);
        let (maker, user) = (ds[20], ds[21]);
        let changer = sc(nr::SEMCTL, &[set as u64, 0, 11, 0]);
        format!("{what} {sender} {maker} {user} {changer}")
    };
    let main = getpid();
    let pid = first(|| {
        say!("{}", last("inside"));
        let message = [1u64, 0];
        say!("send {}", r(sc(nr::MSGSND, &[queue as u64, message.as_ptr() as u64, 1, 0])));
        say!("attach {}", ok(sc(nr::SHMAT, &[segment as u64, 0, 0])));
        say!("set {}", r(sc(nr::SEMCTL, &[set as u64, 0, 16, 1])));
        say!("{}", last("inside"));
        0
    });
    say!("{}", wait(pid));
    let numbers = last("");
    let names = numbers.trim().split(' ').map(|n| match n.parse::<i64>().unwrap() {
        0 => "none",
        n if n == main => "this one",
        n if n == pid => "the first",
        _ => "another",
    });
    say!("outside {:?}", names.collect::<Vec<_>>());
    sc(nr::MSGCTL, &[queue as u64, 0, 0]);
    sc(nr::SHMCTL, &[segment as u64, 0, 0]);
    sc(nr::SEMCTL, &[set as u64, 0, 0, 0]);
}

/// clone3 with `numbers`, the innermost first: the answer in this namespace, or the child's own numbers.
fn clone_as(flags: u64, numbers: &[i32]) -> i64 {
    // struct clone_args of 80 bytes: flags, pidfd, child_tid, parent_tid, exit_signal, stack, stack_size, tls, set_tid,
    // set_tid_size.
    let args = [flags, 0, 0, 0, SIGCHLD, 0, 0, 0, numbers.as_ptr() as u64, numbers.len() as u64];
    match sc(CLONE3, &[args.as_ptr() as u64, 80]) {
        0 => {
            say!("it is {}", getpid());
            exit(0)
        }
        pid => pid,
    }
}

fn set_tid() {
    let kinds = kinds();
    let made = |what: &str, pid: i64| {
        if pid < 0 {
            say!("{what}: {}", r(pid));
        } else {
            say!("{what}: {}", wait(pid));
        }
    };
    made("a first process of 1", clone_as(kinds, &[1]));
    made("a first process of 2", clone_as(kinds, &[2]));
    let pid = first(|| {
        let made = |what: &str, pid: i64| say!("{what}: {} {}", r(pid), if pid > 0 { wait(pid) } else { String::new() });
        made("50", clone_as(0, &[50]));
        made("50 again", clone_as(0, &[50]));
        made("the next", child(|| 0));
        made("30", clone_as(0, &[30]));
        made("the next", child(|| 0));
        made("1", clone_as(0, &[1]));
        made("0", clone_as(0, &[0]));
        made("-1", clone_as(0, &[-1]));
        made("a new one below", clone_as(NEWPID, &[1, 60]));
        made("a new one below, one number", clone_as(NEWPID, &[1]));
        made("more than there are", clone_as(0, &[70; 33]));
        0
    });
    done(pid);
}

fn last_pid() {
    const FILE: &str = "/proc/sys/kernel/ns_last_pid";
    let pid = first(|| {
        say!("{:?}", read(FILE));
        wait(child(|| 0));
        say!("{:?}", read(FILE));
        say!("set {}, {:?}", write(FILE, "99"), read(FILE));
        let pid = child(|| 0);
        say!("then {pid} {}", wait(pid));
        say!("to 5 {}", write(FILE, "5"));
        let pid = child(|| 0);
        say!("then {pid} {}", wait(pid));
        // The first child had 2.
        say!("to 1 {}", write(FILE, "1"));
        let pid = child(|| 0);
        say!("then {pid} {}", wait(pid));
        say!("to -1 {}, to a word {}", write(FILE, "-1"), write(FILE, "x"));
        0
    });
    done(pid);
}

fn join() {
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = first(|| {
        up.put(0);
        go.get();
        0
    });
    up.get();
    let own = open("/proc/self/ns/pid", O_RDONLY);
    let theirs = open(&format!("/proc/{pid}/ns/pid"), O_RDONLY);
    let set = |fd: i64, kind: u64| r(sc(nr::SETNS, &[fd as u64, kind]));
    say!("its own {}", set(own, 0));
    let joiner = child(|| {
        let before = getpid();
        say!("theirs {}, its number stays {}", set(theirs, NEWPID), getpid() == before);
        say!("ns/pid stays {}, for children theirs {}", link("/proc/self/ns/pid") == link(&format!("/proc/{before}/ns/pid")),
            link("/proc/self/ns/pid_for_children") == link(&format!("/proc/{pid}/ns/pid")));
        let pid = child(|| {
            say!("a child: pid {}, ppid {}", getpid(), getppid());
            say!("back out {}", set(own, 0));
            0
        });
        say!("{}", wait(pid));
        say!("back {}", set(own, 0));
        let pid = child(|| i32::from(getpid() == 2));
        say!("{}", wait(pid));
        0
    });
    say!("{}", wait(joiner));
    let joiner = child(|| {
        let pidfd = sc(PIDFD_OPEN, &[pid as u64, 0]);
        second_thread();
        say!("by a pidfd, with a second thread {}", set(pidfd, NEWPID));
        let pid = child(|| {
            say!("pid {}", getpid());
            0
        });
        wait(pid);
        0
    });
    wait(joiner);
    let user = child(|| {
        become_user(1000, 1000, &[]);
        say!("a user {}", set(theirs, 0));
        0
    });
    wait(user);
    go.put(0);
    wait(pid);
}

fn ioctls() {
    let ask = |fd: i64, request: u64| sc(nr::IOCTL, &[fd as u64, request, 0]);
    let (go, up) = (Pipe::new(), Pipe::new());
    let pid = first(|| {
        let own = open("/proc/self/ns/pid", O_RDONLY);
        say!("inside: the parent {}, the owner {}", r(ask(own, 0xb702)), ok(ask(own, 0xb701)));
        up.put(0);
        go.get();
        0
    });
    up.get();
    let fd = open(&format!("/proc/{pid}/ns/pid"), O_RDONLY);
    let parent = ask(fd, 0xb702);
    say!("the parent {}", link(&format!("/proc/self/fd/{parent}")) == link("/proc/self/ns/pid"));
    say!("the owner {}", {
        let owner = ask(fd, 0xb701);
        link(&format!("/proc/self/fd/{owner}")) == link("/proc/self/ns/user")
    });
    say!("the type {:x}", ask(fd, 0xb703));
    // NS_GET_PID_FROM_PIDNS, NS_GET_TGID_FROM_PIDNS, NS_GET_PID_IN_PIDNS, and NS_GET_TGID_IN_PIDNS.
    let ask = |request: u64, id: i64| sc(nr::IOCTL, &[fd as u64, request, id as u64]);
    say!("1 there is here {} {}", ask(0x8004_b706, 1) == pid, ask(0x8004_b707, 1) == pid);
    say!("it is there {} {}", r(ask(0x8004_b708, pid)), r(ask(0x8004_b709, pid)));
    say!("this one is there {}, 40 is here {}", r(ask(0x8004_b708, getpid())), r(ask(0x8004_b706, 40)));
    go.put(0);
    wait(pid);
}

fn threads() {
    let pid = first(|| {
        let tid = std::thread::spawn(|| (sc(nr::GETTID, &[]), getpid(), getppid())).join().unwrap();
        say!("a thread {tid:?}");
        let pid = child(|| 0);
        say!("a child after it {pid} {}", wait(pid));
        // A thread runs a program, and has the number of the process then.
        let pid = child(|| {
            std::thread::spawn(|| {
                let path = c("/proc/self/exe");
                let argv = [path.as_ptr() as u64, c(PID_SHOW).into_raw() as u64, 0];
                sc(nr::EXECVE, &[path.as_ptr() as u64, argv.as_ptr() as u64, [0u64].as_ptr() as u64])
            })
            .join()
            .unwrap() as i32
        });
        say!("{pid} {}", wait(pid));
        let mut words = [0i32; 2];
        let at = words.as_mut_ptr() as u64;
        let pid = sc(nr::CLONE, &[CLONE_PARENT_SETTID | CLONE_CHILD_SETTID | SIGCHLD, 0, at, if cfg!(target_arch = "x86_64") { at + 4 } else { 0 },
            if cfg!(target_arch = "x86_64") { 0 } else { at + 4 }]);
        if pid == 0 {
            say!("the child's word is its number {}", i64::from(words[1]) == getpid());
            exit(0);
        }
        wait(pid);
        say!("the parent's {}", i64::from(words[0]) == pid);
        0
    });
    done(pid);
}

/// reboot(2) of a namespace ends its first process with a signal.
fn reboot() {
    for (name, command) in [("restart", 0x0123_4567u64), ("halt", 0xcdef_0123), ("power off", 0x4321_fedc), ("another", 0x7)] {
        let pid = first(|| {
            // Without these flags the call is refused whatever it asks for.
            let asked = sc(nr::REBOOT, &[0xfee1_dead, 672274793, command, 0]);
            say!("{name} {}", r(asked));
            0
        });
        say!("{}", wait(pid));
    }
}

/// /proc/sys/user/max_pid_namespaces, in a user namespace, whose limit is its own.
fn limit() {
    const FILE: &str = "/proc/sys/user/max_pid_namespaces";
    let pid = child_with(NEWUSER | SIGCHLD, || {
        say!("a file {}", read(FILE).trim().parse::<i64>().is_ok());
        0
    });
    done(pid);
    let pid = child(|| {
        unshare(NEWUSER);
        write("/proc/self/uid_map", "0 0 1");
        say!("set to 1 {}", write(FILE, "1"));
        let one = child_with(NEWPID | SIGCHLD, || {
            sleep_ms(200);
            0
        });
        say!("the first {}, the second {}", ok(one), r(fork_with(NEWPID | SIGCHLD)));
        say!("{}", wait(one));
        sleep_ms(50);
        let two = child_with(NEWPID | SIGCHLD, || 0);
        say!("after its end {}", wait(two));
        0
    });
    done(pid);
}

/// The user of the other processes of a trial whose first process is root.
const OTHER_USER: u32 = 4711;

/// The next word of `pipe`, also when a signal ends a read.
fn word(pipe: &Pipe) -> i64 {
    loop {
        match pipe.get() {
            i64::MIN => {}
            word => return word,
        }
    }
}

/// Whom a call reaches that picks processes by their group, their user, or all together. Outside there are this process and
/// `mate`, both of group G, `other` of a group of its own, and `guest` of group L. The first process of a namespace is of
/// group G too. Inside are its children `twin`, of group G, and `lead`, whose group is L. So G is a group that began outside and has members
/// inside, and L is one that began inside and has a member outside. `ask` is what the first process does, with the number of `lead`, and
/// `look` is what is to be told of each process: by its number, whether it is this process's child, and the process's own number.
struct Trial {
    name: &'static str,
    /// What each process does as it starts: `true` for one that is outside.
    start: fn(bool),
    ask: fn(i64) -> String,
    look: fn(i64, bool) -> String,
}

impl Trial {
    fn run(&self) {
        let end = wait(child(|| {
            self.outside();
            0
        }));
        if end != "exited 0" {
            say!("{}: {end}", self.name);
        }
    }

    fn member(&self, outside: bool, own_group: bool, user: Option<u32>, up: &Pipe, tell: Option<i32>) -> i64 {
        child(|| {
            on_signal(SIGTERM, 0);
            if let Some(user) = user {
                become_user(user, user, &[]);
            }
            if own_group {
                sc(nr::SETPGID, &[0, 0]);
            }
            (self.start)(outside);
            if let Some(fd) = tell {
                send(fd, None);
            }
            up.put(0);
            sleep_ms(20_000);
            0
        })
    }

    fn outside(&self) {
        let user = (three(nr::GETRESUID)[0] == 0).then_some(OTHER_USER);
        sc(nr::SETSID, &[]);
        let (up, joined, asked) = (Pipe::new(), Pipe::new(), Pipe::new());
        let mut pair = [0i32; 2];
        sc(nr::SOCKETPAIR, &[1, 2, 0, pair.as_mut_ptr() as u64]);
        let one = 1u32;
        sc(nr::SETSOCKOPT, &[pair[0] as u64, 1, 16, &raw const one as u64, 4]);
        let mate = self.member(true, false, user, &up, None);
        let other = self.member(true, true, user, &up, None);
        let guest = self.member(true, false, user, &up, None);
        (0..3).for_each(|_| _ = word(&up));
        (self.start)(true);
        on_signal(SIGTERM, handler as *const () as u64);
        let first = first(|| {
            let twin = self.member(false, false, user, &up, None);
            let lead = self.member(false, true, user, &up, Some(pair[1]));
            (self.start)(false);
            word(&joined);
            let answer = (self.ask)(lead);
            sleep_ms(30);
            let look = self.look;
            say!("{}: {answer}; inside: first {}, twin {}, lead {}", self.name, look(1, false), look(twin, true), look(lead, true));
            asked.put(0);
            word(&joined);
            0
        });
        (0..2).for_each(|_| _ = word(&up));
        let lead = receive(pair[0]).0;
        if sc(nr::SETPGID, &[guest as u64, lead as u64]) != 0 {
            say!("the guest did not join");
        }
        joined.put(0);
        word(&asked);
        let look = self.look;
        say!("  outside: this one {}, mate {}, other {}, guest {}", look(getpid(), false), look(mate, true), look(other, true), look(guest, true));
        joined.put(0);
        for pid in [mate, other, guest] {
            kill(pid, SIGKILL);
            wait(pid);
        }
        wait(first);
    }
}

/// How a process does: a child that has ended is asked for, and this process counts what it handled.
fn fate(pid: i64, is_child: bool) -> String {
    if !is_child {
        return format!("handled {}", HANDLED.load(std::sync::atomic::Ordering::SeqCst));
    }
    let mut status = 0i32;
    match sc(nr::WAIT4, &[pid as u64, &raw mut status as u64, 1, 0]) {
        0 => "lives".into(),
        got if got == pid => ended(status),
        got => r(got),
    }
}

fn nice_of(pid: i64, _: bool) -> String {
    (20 - sc(nr::GETPRIORITY, &[0, pid as u64])).to_string()
}

fn io_of(pid: i64, _: bool) -> String {
    format!("{:#x}", sc(nr::IOPRIO_GET, &[1, pid as u64]))
}

/// The user of a trial's other processes, as the first process names it.
fn their_user() -> u64 {
    if three(nr::GETRESUID)[0] == 0 { OTHER_USER.into() } else { 0 }
}

fn reach() {
    fn handled(_: bool) {}
    fn nice(outside: bool) {
        sc(nr::SETPRIORITY, &[0, 0, if outside { 2 } else { 4 }]);
    }
    fn io(outside: bool) {
        sc(nr::IOPRIO_SET, &[1, 0, 0x4000 | if outside { 2 } else { 4 }]);
    }
    fn signal(target: i64) -> String {
        on_signal(SIGTERM, handler as *const () as u64);
        HANDLED.store(0, std::sync::atomic::Ordering::SeqCst);
        r(kill(target, SIGTERM))
    }
    let kills = |name, ask| Trial { name, start: handled, ask, look: fate }.run();
    kills("kill(0)", |_| signal(0));
    kills("kill(-L)", |lead| signal(-lead));
    kills("kill(-1)", |_| signal(-1));
    kills("a pidfd's group", |_| {
        on_signal(SIGTERM, handler as *const () as u64);
        HANDLED.store(0, std::sync::atomic::Ordering::SeqCst);
        r(sc(PIDFD_SEND_SIGNAL, &[sc(PIDFD_OPEN, &[1, 0]) as u64, SIGTERM, 0, 4]))
    });
    kills("SIGIO to -L", |lead| {
        let mut pair = [0i32; 2];
        sc(nr::SOCKETPAIR, &[1, 1, 0, pair.as_mut_ptr() as u64]);
        let own = r(sc(nr::FCNTL, &[pair[0] as u64, 8, -lead as u64]));
        let read = sc(nr::FCNTL, &[pair[0] as u64, 9]);
        let on = r(sc(nr::FCNTL, &[pair[0] as u64, 4, 0x2000]));
        sc(nr::WRITE, &[pair[1] as u64, b"x".as_ptr() as u64, 1]);
        format!("{own} {} {on}", read == -lead || read == 0x1_0000_0000 - lead)
    });
    let nices = |name, ask| Trial { name, start: nice, ask, look: nice_of }.run();
    nices("getpriority of group 0", |_| r(sc(nr::GETPRIORITY, &[1, 0])));
    nices("getpriority of L", |lead| r(sc(nr::GETPRIORITY, &[1, lead as u64])));
    nices("getpriority of the user", |_| r(sc(nr::GETPRIORITY, &[2, their_user()])));
    nices("setpriority of group 0", |_| r(sc(nr::SETPRIORITY, &[1, 0, 7])));
    nices("setpriority of L", |lead| r(sc(nr::SETPRIORITY, &[1, lead as u64, 7])));
    nices("setpriority of the user", |_| r(sc(nr::SETPRIORITY, &[2, their_user(), 7])));
    let ios = |name, ask| Trial { name, start: io, ask, look: io_of }.run();
    ios("ioprio_get of group 0", |_| r(sc(nr::IOPRIO_GET, &[2, 0])));
    ios("ioprio_get of L", |lead| r(sc(nr::IOPRIO_GET, &[2, lead as u64])));
    ios("ioprio_get of the user", |_| r(sc(nr::IOPRIO_GET, &[3, their_user()])));
    ios("ioprio_set of group 0", |_| r(sc(nr::IOPRIO_SET, &[2, 0, 0x4006])));
    ios("ioprio_set of L", |lead| r(sc(nr::IOPRIO_SET, &[2, lead as u64, 0x4006])));
    ios("ioprio_set of the user", |_| r(sc(nr::IOPRIO_SET, &[3, their_user(), 0x4006])));
}

/// A terminal of a session that began outside, waits for a group that did, and the limit of processes.
fn reach_more() {
    let end = wait(child(|| {
        sc(nr::SETSID, &[]);
        let main = open("/dev/ptmx", O_RDWR | 0o400);
        let (mut number, unlock) = (0u32, 0u32);
        sc(nr::IOCTL, &[main as u64, 0x4004_5431, &raw const unlock as u64]);
        sc(nr::IOCTL, &[main as u64, 0x8004_5430, &raw mut number as u64]);
        let tty = open(&format!("/dev/pts/{number}"), O_RDWR) as u64;
        say!("the terminal {}", ok(sc(nr::IOCTL, &[tty, 0x540e, 0])));
        let mate = child(|| {
            sleep_ms(20_000);
            0
        });
        let pid = first(|| {
            let ask = |request: u64| {
                let mut found = -7i32;
                let got = sc(nr::IOCTL, &[tty, request, &raw mut found as u64]);
                format!("{} {found}", r(got))
            };
            let front = |group: i64| {
                let group = group as i32;
                r(sc(nr::IOCTL, &[tty, 0x5410, &raw const group as u64]))
            };
            // SIGTTOU is ignored.
            on_signal(22, 1);
            say!("its group {}, its session {}", ask(0x540f), ask(0x5429));
            let up = Pipe::new();
            let lead = child(|| {
                sc(nr::SETPGID, &[0, 0]);
                up.put(0);
                sleep_ms(20_000);
                0
            });
            word(&up);
            say!("to 0 {}, to 40 {}, to its child's {}, then {}", front(0), front(40), front(lead), ask(0x540f) == format!("0 {lead}"));
            sc(nr::WRITE, &[main as u64, b"\x03".as_ptr() as u64, 1]);
            say!("Ctrl-C there {}", wait(lead));
            let mut status = 0i32;
            let mut waits = |who: i64| {
                let twin = child(|| 3);
                let got = sc(nr::WAIT4, &[who as u64, &raw mut status as u64, 0, 0]);
                if got != twin {
                    wait(twin);
                }
                format!("{} {}", if got == twin { "it".into() } else { r(got) }, ended(status))
            };
            say!("waitpid(0) {}", waits(0));
            say!("waitpid(-40) {}", waits(-40));
            let twin = child(|| 4);
            let mut info = [0i32; 32];
            say!("waitid of group 0 {}, {}", r(sc(nr::WAITID, &[2, 0, info.as_mut_ptr() as u64, 4, 0])), info[4] == twin as i32);
            0
        });
        say!("{}", wait(pid));
        say!("the mate {}", fate(mate, true));
        kill(mate, SIGKILL);
        wait(mate);
        0
    }));
    if end != "exited 0" {
        say!("{end}");
    }
    // How many processes the user may have: three of them are outside.
    let user = if three(nr::GETRESUID)[0] == 0 { OTHER_USER } else { 1000 };
    let end = wait(child(|| {
        let up = Pipe::new();
        let outside: Vec<i64> = (0..3)
            .map(|_| {
                child(|| {
                    if user == OTHER_USER {
                        become_user(user, user, &[]);
                    }
                    up.put(0);
                    sleep_ms(20_000);
                    0
                })
            })
            .collect();
        (0..3).for_each(|_| _ = word(&up));
        let pid = first(|| {
            if user == OTHER_USER {
                become_user(user, user, &[]);
            }
            let limits = [3u64, 3];
            say!("a limit of 3 {}", r(sc(nr::PRLIMIT64, &[0, 6, limits.as_ptr() as u64, 0])));
            let made: Vec<i64> = (0..3)
                .map(|_| {
                    child(|| {
                        sleep_ms(20_000);
                        0
                    })
                })
                .collect();
            say!("forks {:?}", made.iter().map(|&pid| ok(pid)).collect::<Vec<_>>());
            0
        });
        say!("{}", wait(pid));
        for pid in outside {
            kill(pid, SIGKILL);
            wait(pid);
        }
        0
    }));
    if end != "exited 0" {
        say!("{end}");
    }
    if user == OTHER_USER {
        makers_limit();
    }
}

/// The limit of whoever makes a user namespace holds for all in it, also when one of them takes a higher one.
fn makers_limit() {
    const USER: u32 = OTHER_USER + 1;
    let limit = |soft: u64| sc(nr::PRLIMIT64, &[0, 6, [soft, 100].as_ptr() as u64, 0]);
    let end = wait(child(|| {
        let up = Pipe::new();
        let sleeper = || {
            child(|| {
                up.put(0);
                sleep_ms(20_000);
                0
            })
        };
        limit(5);
        become_user(USER, USER, &[]);
        let beside = [sleeper(), sleeper()];
        (0..2).for_each(|_| _ = word(&up));
        let pid = child_with(NEWUSER | NEWPID | SIGCHLD, || {
            say!("a limit of 5 with 3 outside, and 100 inside {}", r(limit(100)));
            say!("forks {:?}", [(); 3].map(|()| ok(sleeper())));
            0
        });
        say!("{}", wait(pid));
        let more = [(); 3].map(|()| sleeper());
        say!("outside again {:?}", more.map(ok));
        // It is not sent to its caller.
        say!("kill(-1) of an ordinary user {}", r(kill(-1, SIGKILL)));
        for pid in beside.into_iter().chain(more).filter(|&pid| pid > 0) {
            say!("one {}", wait(pid));
        }
        say!("kill(-1) without another process {}", r(kill(-1, SIGKILL)));
        0
    }));
    say!("{end}");
}

/// The sender of what waits in a socket keeps its number, though another process has it by then, and though many came since.
fn sender_numbers() {
    const FILE: &str = "/proc/sys/kernel/ns_last_pid";
    let mut outer = [0i32; 2];
    sc(nr::SOCKETPAIR, &[1, 2, 0, outer.as_mut_ptr() as u64]);
    let one = 1u32;
    let told = |fd: i32| sc(nr::SETSOCKOPT, &[fd as u64, 1, 16, &raw const one as u64, 4]);
    told(outer[0]);
    let pid = first(|| {
        let mut pair = [0i32; 2];
        sc(nr::SOCKETPAIR, &[1, 1, 0, pair.as_mut_ptr() as u64]);
        told(pair[0]);
        // The name of an unbound listener is given by the kernel, or is one of its own.
        let name = *b"\x01\0\0ns-cases-sender";
        let listener = sc(nr::SOCKET, &[1, 1, 0]);
        sc(nr::BIND, &[listener as u64, name.as_ptr() as u64, name.len() as u64]);
        sc(nr::LISTEN, &[listener as u64, 5]);
        let (up, go) = (Pipe::new(), Pipe::new());
        let sender = child(|| {
            let bytes = vec![b'x'; 262_145];
            let iov = [bytes.as_ptr() as u64, bytes.len() as u64];
            let message = Message { name: 0, name_len: 0, iov: &iov, iov_len: 1, control: std::ptr::null_mut(), control_len: 0, flags: 0 };
            let to = sc(nr::SOCKET, &[1, 1, 0]);
            say!("connect {}", r(sc(nr::CONNECT, &[to as u64, name.as_ptr() as u64, name.len() as u64])));
            send(outer[1], None);
            up.put(0);
            say!("sent {}", r(sc(nr::SENDMSG, &[pair[1] as u64, &raw const message as u64, 0])));
            go.get();
            0
        });
        word(&up);
        let mut left = 262_145;
        let mut seen: Vec<i64> = Vec::new();
        let take = |left: &mut i64, until: i64, seen: &mut Vec<i64>| {
            let mut bytes = vec![0u8; 65_536];
            while *left > until {
                let iov = [bytes.as_mut_ptr() as u64, (*left - until).min(65_536) as u64];
                let mut control = [0u64; 8];
                let mut message =
                    Message { name: 0, name_len: 0, iov: &iov, iov_len: 1, control: control.as_mut_ptr(), control_len: 64, flags: 0 };
                let got = sc(nr::RECVMSG, &[pair[0] as u64, &raw mut message as u64, 0]);
                if got <= 0 {
                    say!("recvmsg {}", r(got));
                    break;
                }
                *left -= got;
                let from = i64::from(control[2] as u32);
                if seen.last() != Some(&from) {
                    seen.push(from);
                }
            }
        };
        take(&mut left, 1, &mut seen);
        go.put(0);
        say!("the sender {sender} {}", wait(sender));
        say!("again from 2 {}", write(FILE, "1"));
        let next = child(|| {
            sleep_ms(20_000);
            0
        });
        say!("the next one is {next}");
        take(&mut left, 0, &mut seen);
        say!("from {seen:?}");
        let connection = sc(nr::ACCEPT, &[listener as u64, 0, 0]);
        let (mut found, mut len) = ([0u32; 3], 12u32);
        sc(nr::GETSOCKOPT, &[connection as u64, 1, 17, found.as_mut_ptr() as u64, &raw mut len as u64]);
        say!("SO_PEERCRED of a connection from it {}", found[0]);
        // One more waits while many come and go.
        let last = child(|| {
            send(pair[1], None);
            0
        });
        wait(last);
        (0..200).for_each(|_| _ = wait(child(|| 0)));
        say!("after 200 more {}", receive(pair[0]).0 == last);
        kill(next, SIGKILL);
        wait(next);
        0
    });
    done(pid);
    let from = receive(outer[0]).0;
    say!("outside {}", from > 1 && from != pid);
}
