//! What clone(2), clone3(2), and the calls that a C library makes around a thread answer, as text.
//!
//! Each function makes the calls with the kernel's own arguments and writes down what they gave.
//! `clone_cases.txt` holds what Linux answered to the same code, so a case passes when Breenix gives the
//! same text (`suite_clone`). Nothing here names a process ID, a descriptor, a time, or an address: they are
//! compared here, and the text says whether they were right.
//!
//! The flags, the structure, its sizes, and the arguments' order on each processor are those of clone(2); the
//! robust list is that of set_robust_list(2) and the kernel's document "The robust futex ABI"; the numbers are
//! those of the rust-lang libc crate.
use std::fmt::Write as _;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering::SeqCst};

pub type Case = (&'static str, fn() -> String);

pub const CASES: &[Case] = &[
    ("clone-refusals", clone_refusals),
    ("clone3-refusals", clone3_refusals),
    ("sizes", sizes),
    ("threads", threads),
    ("registers", registers),
    ("child-word", child_word),
    ("without-clone3", without_clone3),
    ("pidfd", pidfd),
    ("set-tid", set_tid),
    ("exit-signals", exit_signals),
    ("parent", parent),
    ("signals", signals),
    ("shared-memory", shared_memory),
    ("vfork-forms", vfork_forms),
    ("tid-address", tid_address),
    ("robust-list", robust_list),
    ("robust-ends", robust_ends),
    ("library-calls", library_calls),
];

#[cfg(target_arch = "aarch64")]
mod nr {
    pub const FCNTL: u64 = 25;
    pub const CLOSE: u64 = 57;
    pub const PPOLL: u64 = 73;
    pub const EXIT_GROUP: u64 = 94;
    pub const WAITID: u64 = 95;
    pub const SET_TID_ADDRESS: u64 = 96;
    pub const FUTEX: u64 = 98;
    pub const SET_ROBUST_LIST: u64 = 99;
    pub const GET_ROBUST_LIST: u64 = 100;
    pub const NANOSLEEP: u64 = 101;
    pub const KILL: u64 = 129;
    pub const TGKILL: u64 = 131;
    pub const SIGALTSTACK: u64 = 132;
    pub const SIGACTION: u64 = 134;
    pub const SIGPROCMASK: u64 = 135;
    pub const SIGTIMEDWAIT: u64 = 137;
    pub const SETRESUID: u64 = 147;
    pub const PRCTL: u64 = 167;
    pub const GETPID: u64 = 172;
    pub const GETPPID: u64 = 173;
    pub const GETTID: u64 = 178;
    pub const MUNMAP: u64 = 215;
    pub const CLONE: u64 = 220;
    pub const EXECVE: u64 = 221;
    pub const MMAP: u64 = 222;
    pub const MADVISE: u64 = 233;
    pub const WAIT4: u64 = 260;
    pub const SECCOMP: u64 = 277;
    pub const MEMBARRIER: u64 = 283;
}
#[cfg(target_arch = "x86_64")]
mod nr {
    pub const CLOSE: u64 = 3;
    pub const MMAP: u64 = 9;
    pub const MUNMAP: u64 = 11;
    pub const SIGACTION: u64 = 13;
    pub const SIGPROCMASK: u64 = 14;
    pub const MADVISE: u64 = 28;
    pub const NANOSLEEP: u64 = 35;
    pub const GETPID: u64 = 39;
    pub const CLONE: u64 = 56;
    pub const EXECVE: u64 = 59;
    pub const WAIT4: u64 = 61;
    pub const KILL: u64 = 62;
    pub const FCNTL: u64 = 72;
    pub const GETPPID: u64 = 110;
    pub const SETRESUID: u64 = 117;
    pub const SIGTIMEDWAIT: u64 = 128;
    pub const SIGALTSTACK: u64 = 131;
    pub const PRCTL: u64 = 157;
    pub const GETTID: u64 = 186;
    pub const FUTEX: u64 = 202;
    pub const SET_TID_ADDRESS: u64 = 218;
    pub const EXIT_GROUP: u64 = 231;
    pub const TGKILL: u64 = 234;
    pub const WAITID: u64 = 247;
    pub const PPOLL: u64 = 271;
    pub const SET_ROBUST_LIST: u64 = 273;
    pub const GET_ROBUST_LIST: u64 = 274;
    pub const SECCOMP: u64 = 317;
    pub const MEMBARRIER: u64 = 324;
}
const CLONE3: u64 = 435;

#[cfg(target_arch = "aarch64")]
fn sc(number: u64, a: &[u64]) -> i64 {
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

const VM: u64 = 0x100;
const FS: u64 = 0x200;
const FILES: u64 = 0x400;
const SIGHAND: u64 = 0x800;
const PIDFD: u64 = 0x1000;
const PTRACE: u64 = 0x2000;
const VFORK: u64 = 0x4000;
const PARENT: u64 = 0x8000;
const THREAD: u64 = 0x1_0000;
const NEWNS: u64 = 0x2_0000;
const SYSVSEM: u64 = 0x4_0000;
const SETTLS: u64 = 0x8_0000;
const PARENT_SETTID: u64 = 0x10_0000;
const CHILD_CLEARTID: u64 = 0x20_0000;
const DETACHED: u64 = 0x40_0000;
const UNTRACED: u64 = 0x80_0000;
const CHILD_SETTID: u64 = 0x100_0000;
const NEWIPC: u64 = 0x800_0000;
const IO: u64 = 0x8000_0000;
const CLEAR_SIGHAND: u64 = 0x1_0000_0000;
const INTO_CGROUP: u64 = 0x2_0000_0000;
const A_THREAD: u64 = VM | FS | FILES | SIGHAND | THREAD | SYSVSEM;

const WNOHANG: u64 = 1;
const WEXITED: u64 = 4;
const WCLONE: u64 = 0x8000_0000;
const WALL: u64 = 0x4000_0000;

const SIGKILL: i32 = 9;
const SIGUSR1: i32 = 10;
const SIGUSR2: i32 = 12;
const SIGCHLD: i32 = 17;

fn errno(result: i64) -> String {
    let name = match -result {
        1 => "EPERM", 3 => "ESRCH", 4 => "EINTR", 7 => "E2BIG", 9 => "EBADF", 10 => "ECHILD", 11 => "EAGAIN", 12 => "ENOMEM",
        14 => "EFAULT", 17 => "EEXIST", 22 => "EINVAL", 38 => "ENOSYS", 95 => "EOPNOTSUPP", 110 => "ETIMEDOUT",
        0 => "0",
        1..=i64::MAX => return format!("error {}", -result),
        _ => "ok",
    };
    name.into()
}
fn exit(code: u64) -> ! {
    sc(nr::EXIT_GROUP, &[code]);
    unreachable!()
}
fn sleep_ms(ms: u64) {
    let time = [ms / 1000, ms % 1000 * 1_000_000];
    sc(nr::NANOSLEEP, &[time.as_ptr() as u64, 0]);
}
/// Whether `done` holds within about two seconds.
fn within(done: impl Fn() -> bool) -> bool {
    for _ in 0..2000 {
        if done() { return true; }
        sleep_ms(1);
    }
    done()
}
fn getpid() -> i32 { sc(nr::GETPID, &[]) as i32 }
fn gettid() -> i32 { sc(nr::GETTID, &[]) as i32 }
fn wait_as(pid: i32, options: u64) -> (i64, i32) {
    let mut status = 0i32;
    (sc(nr::WAIT4, &[pid as u64, &raw mut status as u64, options, 0]), status)
}
fn status_text(status: i32) -> String {
    if status & 0x7f == 0 { format!("exited {}", status >> 8) } else { format!("killed {}", status & 0x7f) }
}
fn wait(pid: i32) -> String {
    let (got, status) = wait_as(pid, WALL);
    if got == i64::from(pid) { status_text(status) } else { format!("wait {}", errno(got)) }
}
/// clone(2) of a child that shares nothing, runs `body`, and exits with what it gives.
fn child(flags: u64, body: impl FnOnce() -> u64) -> i32 {
    match clone(flags, 0, 0, 0, 0) {
        0 => exit(body()),
        pid => {
            assert!(pid > 0, "clone: {pid}");
            pid as i32
        }
    }
}
/// A case in a process of its own, so that what it leaves behind goes with it. Its text comes back through memory.
fn apart(body: impl FnOnce(&mut String)) -> String {
    const ROOM: usize = 65536;
    let shared = sc(nr::MMAP, &[0, ROOM as u64, 3, 0x21, u64::MAX, 0]);
    assert!(shared > 0, "mmap");
    // SAFETY: the mapping is of this size, and shared with the one child that writes it.
    let bytes = unsafe { core::slice::from_raw_parts_mut(shared as *mut u8, ROOM) };
    let pid = child(SIGCHLD as u64, || {
        let mut log = String::new();
        body(&mut log);
        bytes[..log.len()].copy_from_slice(log.as_bytes());
        0
    });
    let end = wait(pid);
    let length = bytes.iter().position(|&byte| byte == 0).unwrap_or(ROOM);
    let mut text = String::from_utf8_lossy(&bytes[..length]).into_owned();
    if end != "exited 0" { let _ = writeln!(text, "the case {end}"); }
    sc(nr::MUNMAP, &[shared as u64, ROOM as u64]);
    text
}
/// A shared page of words, zero at first.
fn page() -> &'static [AtomicU32] {
    let at = sc(nr::MMAP, &[0, 4096, 3, 0x21, u64::MAX, 0]);
    assert!(at > 0, "mmap");
    // SAFETY: a new mapping of this size, which nobody unmaps.
    unsafe { core::slice::from_raw_parts(at as *const AtomicU32, 1024) }
}
fn at(word: &AtomicU32) -> u64 { word as *const AtomicU32 as u64 }

/// clone(2) in the processor's own order.
fn clone(flags: u64, stack: u64, parent_tid: u64, child_tid: u64, tls: u64) -> i64 {
    #[cfg(target_arch = "aarch64")]
    let rest = [tls, child_tid];
    #[cfg(target_arch = "x86_64")]
    let rest = [child_tid, tls];
    sc(nr::CLONE, &[flags, stack, parent_tid, rest[0], rest[1]])
}

/// struct clone_args of clone(2).
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Args {
    flags: u64,
    pidfd: u64,
    child_tid: u64,
    parent_tid: u64,
    exit_signal: u64,
    stack: u64,
    stack_size: u64,
    tls: u64,
    set_tid: u64,
    set_tid_size: u64,
    cgroup: u64,
}
const SIZE: u64 = 88;
fn clone3(args: &Args) -> i64 { sc(CLONE3, &[args as *const Args as u64, SIZE]) }

const STACK: u64 = 65536;
fn stack() -> u64 {
    let base = sc(nr::MMAP, &[0, STACK, 3, 0x22, u64::MAX, 0]);
    assert!(base > 0, "mmap");
    base as u64
}
/// Make a thread, or another child on this memory, that runs `body` with `word` on a stack of its own and then
/// ends, by clone3 or by clone.
fn start(new: bool, mut args: Args, body: extern "C" fn(u64), word: u64) -> i64 {
    let low = stack();
    let top = (low + STACK - 32) as *mut u64;
    // SAFETY: the words are on the new stack, which nobody uses yet.
    unsafe {
        top.write(body as *const () as u64);
        top.add(1).write(word);
    }
    (args.stack, args.stack_size) = (low, STACK - 32);
    #[cfg(target_arch = "aarch64")]
    let last = [args.tls, args.child_tid];
    #[cfg(target_arch = "x86_64")]
    let last = [args.child_tid, args.tls];
    let (number, a) = if new {
        (CLONE3, [&raw const args as u64, SIZE, 0, 0, 0])
    } else {
        let parent_tid = if args.flags & PIDFD != 0 { args.pidfd } else { args.parent_tid };
        (nr::CLONE, [args.flags | args.exit_signal, top as u64, parent_tid, last[0], last[1]])
    };
    let result: i64;
    // SAFETY: the new thread runs only `body` on its own stack, and then ends.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("svc #0", "cbnz x0, 2f", "ldp x9, x0, [sp]", "blr x9", "mov x0, #0", "mov x8, #93", "svc #0", "2:",
            in("x8") number, inlateout("x0") a[0] => result, in("x1") a[1], in("x2") a[2], in("x3") a[3], in("x4") a[4],
            lateout("x9") _, lateout("x30") _, clobber_abi("C"));
    }
    // SAFETY: as above.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("syscall", "test rax, rax", "jnz 2f", "pop rax", "mov rdi, [rsp]", "sub rsp, 8", "call rax",
            "xor edi, edi", "mov eax, 60", "syscall", "2:", inlateout("rax") number as i64 => result, in("rdi") a[0],
            in("rsi") a[1], in("rdx") a[2], in("r10") a[3], in("r8") a[4], clobber_abi("C"));
    }
    result
}
extern "C" fn nothing(_: u64) {}
/// Wait until the kernel has cleared `word`, a CLONE_CHILD_CLEARTID one, with futex(2)'s shared wait.
fn joined(word: &AtomicU32) -> bool {
    let limit = [2u64, 0];
    loop {
        let value = word.load(SeqCst);
        if value == 0 { return true; }
        if sc(nr::FUTEX, &[at(word), 0, u64::from(value), limit.as_ptr() as u64]) == -110 { return false; }
    }
}

/// No signal of a child's end may end this process.
fn block_all() { sc(nr::SIGPROCMASK, &[0, &raw const ALL as u64, 0, 8]); }
static ALL: u64 = u64::MAX;

/// What a call that may make a child gave; the child ends at once, and is waited for.
fn outcome(result: i64) -> String {
    match result {
        0 => exit(0),
        1.. => {
            let (got, _) = wait_as(result as i32, WALL);
            if got == result { "a child".into() } else { format!("made one, and wait gives {}", errno(got)) }
        }
        _ => errno(result),
    }
}

fn clone_refusals() -> String {
    apart(|log| {
        block_all();
        let word = page();
        let chld = SIGCHLD as u64;
        for (what, flags) in [
            ("nothing", 0),
            ("SIGCHLD", chld),
            ("a signal of 64", 64),
            ("a signal of 65", 65),
            ("a signal of 255", 255),
            ("SIGHAND alone", SIGHAND | chld),
            ("SIGHAND and THREAD", SIGHAND | THREAD),
            ("VM and THREAD", VM | THREAD),
            ("THREAD alone", THREAD),
            ("NEWNS and FS", NEWNS | FS | chld),
            ("NEWIPC and SYSVSEM", NEWIPC | SYSVSEM | chld),
            ("PIDFD and PARENT_SETTID", PIDFD | PARENT_SETTID | chld),
            ("PIDFD and DETACHED", PIDFD | DETACHED | chld),
            ("DETACHED", DETACHED | chld),
            ("PTRACE", PTRACE | chld),
            ("UNTRACED", UNTRACED | chld),
            ("IO", IO | chld),
            ("FILES, FS, and SYSVSEM", FILES | FS | SYSVSEM | chld),
            ("a flag above 32 bits", CLEAR_SIGHAND | chld),
        ] {
            let _ = writeln!(log, "{what}: {}", outcome(clone(flags, 0, at(&word[0]), at(&word[1]), 0)));
        }
        let _ = writeln!(log, "PARENT_SETTID at 0: {}", outcome(clone(PARENT_SETTID | chld, 0, 0, 0, 0)));
        let _ = writeln!(log, "CHILD_SETTID at 0: {}", outcome(clone(CHILD_SETTID | chld, 0, 0, 0, 0)));
        let _ = writeln!(log, "CHILD_CLEARTID at 0: {}", outcome(clone(CHILD_CLEARTID | chld, 0, 0, 0, 0)));
        let _ = writeln!(log, "PARENT_SETTID at 1: {}", outcome(clone(PARENT_SETTID | chld, 0, 1, 0, 0)));
        let _ = writeln!(log, "PIDFD at 0: {}", outcome(clone(PIDFD | chld, 0, 0, 0, 0)));
    })
}

fn clone3_refusals() -> String {
    apart(|log| {
        block_all();
        let word = page();
        let chld = SIGCHLD as u64;
        let ok = Args { exit_signal: chld, ..Args::default() };
        let mut one = |what: &str, args: Args| {
            let _ = writeln!(log, "{what}: {}", outcome(clone3(&args)));
        };
        one("nothing", Args::default());
        one("SIGCHLD", ok);
        one("SIGCHLD in the flags", Args { flags: chld, ..Args::default() });
        one("an exit signal of 64", Args { exit_signal: 64, ..ok });
        one("an exit signal of 65", Args { exit_signal: 65, ..ok });
        one("an exit signal of 256", Args { exit_signal: 256, ..ok });
        one("an exit signal above 32 bits", Args { exit_signal: 1 << 32 | chld, ..ok });
        one("DETACHED", Args { flags: DETACHED, ..ok });
        one("a flag that is none", Args { flags: 1 << 40, ..ok });
        one("SIGHAND alone", Args { flags: SIGHAND, ..ok });
        one("VM and THREAD", Args { flags: VM | THREAD, ..Args::default() });
        one("a thread with an exit signal", Args { flags: A_THREAD, stack: stack(), stack_size: STACK, ..ok });
        one("PARENT with an exit signal", Args { flags: PARENT, ..ok });
        one("SIGHAND and CLEAR_SIGHAND", Args { flags: VM | SIGHAND | CLEAR_SIGHAND, stack: stack(), stack_size: STACK, ..ok });
        one("NEWNS and FS", Args { flags: NEWNS | FS, ..ok });
        one("NEWIPC and SYSVSEM", Args { flags: NEWIPC | SYSVSEM, ..ok });
        one("a stack without a size", Args { stack: stack(), ..ok });
        one("a size without a stack", Args { stack_size: STACK, ..ok });
        one("a stack past the end", Args { stack: 1 << 63, stack_size: STACK, ..ok });
        one("a stack that wraps", Args { stack: u64::MAX - 15, stack_size: STACK, ..ok });
        one("a stack that is not mapped", Args { stack: 65536, stack_size: 16, ..ok });
        one("set_tid without a size", Args { set_tid: at(&word[0]), ..ok });
        one("a size without set_tid", Args { set_tid_size: 1, ..ok });
        one("33 numbers in set_tid", Args { set_tid: at(&word[0]), set_tid_size: 33, ..ok });
        one("set_tid that is not mapped", Args { set_tid: 8, set_tid_size: 1, ..ok });
        one("a number of 0 in set_tid", Args { set_tid: at(&word[0]), set_tid_size: 1, ..ok });
        one("INTO_CGROUP of no descriptor", Args { flags: INTO_CGROUP, cgroup: 999, ..ok });
        one("INTO_CGROUP above an int", Args { flags: INTO_CGROUP, cgroup: 1 << 40, ..ok });
        one("a cgroup without its flag", Args { cgroup: 999, ..ok });
        one("PIDFD at 0", Args { flags: PIDFD, ..ok });
        one("PIDFD and PARENT_SETTID", Args { flags: PIDFD | PARENT_SETTID, pidfd: at(&word[1]), parent_tid: at(&word[2]), ..ok });
        one("PIDFD and PARENT_SETTID in one place", Args { flags: PIDFD | PARENT_SETTID, pidfd: at(&word[1]), parent_tid: at(&word[1]), ..ok });
        one("PARENT_SETTID at 1", Args { flags: PARENT_SETTID, parent_tid: 1, ..ok });
        one("words without their flags", Args { pidfd: 1, child_tid: 1, parent_tid: 1, tls: 1, ..ok });
        let _ = writeln!(log, "no arguments: {}", outcome(sc(CLONE3, &[0, SIZE])));
        let _ = writeln!(log, "arguments that are not mapped: {}", outcome(sc(CLONE3, &[8, SIZE])));
    })
}

fn sizes() -> String {
    apart(|log| {
        #[repr(C, align(4096))]
        struct Long([u64; 1024]);
        let mut long = Long([0; 1024]);
        long.0[4] = SIGCHLD as u64;
        let from = long.0.as_mut_ptr();
        for size in [0, 63, 64, 65, 72, 80, 87, 88, 96, 4096, 4097] {
            let _ = writeln!(log, "{size} bytes: {}", outcome(sc(CLONE3, &[from as u64, size])));
        }
        let _ = writeln!(log, "a size above 32 bits: {}", outcome(sc(CLONE3, &[from as u64, 1 << 32 | 88])));
        // SAFETY: a word of the same array, after the structure.
        unsafe { from.add(11).write_volatile(1) };
        let _ = writeln!(log, "88 bytes before one that is set: {}", outcome(sc(CLONE3, &[from as u64, 88])));
        let _ = writeln!(log, "96 bytes, the last ones set: {}", outcome(sc(CLONE3, &[from as u64, 96])));
        // Fields past the size count as 0.
        // SAFETY: the word is `cgroup`, then `set_tid_size`.
        unsafe { from.add(11).write_volatile(0); from.add(9).write_volatile(1) };
        let _ = writeln!(log, "set_tid_size past 64 bytes: {}", outcome(sc(CLONE3, &[from as u64, 64])));
    })
}

/// What a thread writes down of itself: at `word`, its page.
extern "C" fn itself(word: u64) {
    // SAFETY: the page the starter made, which it keeps.
    let page = unsafe { core::slice::from_raw_parts(word as *const AtomicU32, 1024) };
    page[10].store(gettid() as u32, SeqCst);
    page[11].store(getpid() as u32, SeqCst);
    page[12].store(sc(nr::GETPPID, &[]) as u32, SeqCst);
    // The kernel wrote it before the thread ran.
    page[13].store(page[2].load(SeqCst), SeqCst);
    let pointer = thread_pointer();
    page[14].store(pointer as u32, SeqCst);
    page[15].store((pointer >> 32) as u32, SeqCst);
    page[16].store(1, SeqCst);
    while page[20].load(SeqCst) == 0 { sleep_ms(1); }
}
#[cfg(target_arch = "aarch64")]
fn thread_pointer() -> u64 {
    let value: u64;
    // SAFETY: each program may read this register.
    unsafe { core::arch::asm!("mrs {}, tpidr_el0", out(reg) value, options(nomem, nostack)) };
    value
}
#[cfg(target_arch = "x86_64")]
fn thread_pointer() -> u64 {
    let mut value = 0u64;
    // arch_prctl(ARCH_GET_FS).
    sc(158, &[0x1003, &raw mut value as u64]);
    value
}

fn threads() -> String {
    let mut log = String::new();
    for new in [true, false] {
        let _ = writeln!(log, "{}", if new { "clone3" } else { "clone" });
        log += &apart(|log| {
            let page = page();
            let tls = at(&page[512]);
            page[3].store(7, SeqCst);
            let made = start(new, Args {
                flags: A_THREAD | SETTLS | PARENT_SETTID | CHILD_SETTID | CHILD_CLEARTID,
                parent_tid: at(&page[1]), child_tid: at(&page[2]), tls, ..Args::default()
            }, itself, at(&page[0]));
            let _ = writeln!(log, "made {}", made > 0);
            // The parent's word is written before the call returns.
            let _ = writeln!(log, "parent's word is its number {}", i64::from(page[1].load(SeqCst)) == made);
            let ran = within(|| page[16].load(SeqCst) != 0);
            let word = |i: usize| i64::from(page[i].load(SeqCst));
            let _ = writeln!(log, "ran {ran}, gettid {}, child's word {}", word(10) == made, word(13) == made);
            let _ = writeln!(log, "getpid {}, getppid {}", word(11) == i64::from(getpid()), word(12) == sc(nr::GETPPID, &[]));
            let _ = writeln!(log, "thread pointer {}", (word(15) as u64) << 32 | word(14) as u64 == tls);
            let _ = writeln!(log, "not cleared while it runs {}", word(2) == made);
            let _ = writeln!(log, "a word beside is left {}", word(3) == 7);
            let _ = writeln!(log, "wait4 {}, tgkill 0 {}", errno(wait_as(made as i32, WALL).0), errno(sc(nr::TGKILL, &[getpid() as u64, made as u64, 0])));
            page[20].store(1, SeqCst);
            let _ = writeln!(log, "cleared and woken at its end {}", joined(&page[2]));
            let gone = within(|| sc(nr::TGKILL, &[getpid() as u64, made as u64, 0]) == -3);
            let _ = writeln!(log, "gone {gone}");
            // Without CLONE_SETTLS it has its maker's.
            page[16].store(0, SeqCst);
            let made = start(new, Args { flags: A_THREAD | CHILD_CLEARTID, child_tid: at(&page[2]), ..Args::default() }, itself, at(&page[0]));
            page[2].store(1, SeqCst);
            let ran = within(|| page[16].load(SeqCst) != 0);
            let _ = writeln!(log, "without SETTLS {ran} {} {}", made > 0, (word(15) as u64) << 32 | word(14) as u64 == thread_pointer());
            page[20].store(1, SeqCst);
            let _ = writeln!(log, "and ends {}", joined(&page[2]));
        });
    }
    log
}

/// A child of the call goes on with its maker's registers, but for the result.
fn registers() -> String {
    apart(|log| {
        for new in [true, false] {
            let args = Args { exit_signal: SIGCHLD as u64, ..Args::default() };
            let (number, a, b) = if new { (CLONE3, &raw const args as u64, SIZE) } else { (nr::CLONE, SIGCHLD as u64, 0) };
            let (result, one, two, float): (i64, u64, u64, u64);
            // SAFETY: a fork, whose child runs on its own copy of this stack.
            #[cfg(target_arch = "aarch64")]
            unsafe {
                core::arch::asm!("mov x20, #11", "mov x7, #22", "fmov d9, x20", "svc #0", "fmov {f}, d9", "mov {o}, x20", "mov {t}, x7",
                    f = out(reg) float, o = out(reg) one, t = out(reg) two, in("x8") number, inlateout("x0") a => result,
                    in("x1") b, in("x2") 0, in("x3") 0, in("x4") 0, out("x20") _, out("x7") _, out("d9") _);
            }
            // SAFETY: as above.
            #[cfg(target_arch = "x86_64")]
            unsafe {
                core::arch::asm!("mov r12, 11", "mov r9, 22", "movq xmm9, r12", "syscall", "movq {f}, xmm9", "mov {o}, r12", "mov {t}, r9",
                    f = lateout(reg) float, o = lateout(reg) one, t = lateout(reg) two, inlateout("rax") number as i64 => result,
                    in("rdi") a, in("rsi") b, in("rdx") 0, in("r10") 0, in("r8") 0, out("r9") _, out("r12") _, out("rcx") _, out("r11") _, out("xmm9") _);
            }
            if result == 0 { exit((one + two + float) & 0xff); }
            let _ = writeln!(log, "{}: child {}, maker {}", if new { "clone3" } else { "clone" }, wait(result as i32), one + two + float);
        }
    })
}

fn word_at(address: u64) -> u32 {
    // SAFETY: each caller gives a word that it has mapped.
    unsafe { (address as *const u32).read_volatile() }
}

/// CLONE_CHILD_SETTID on a copy of the memory.
fn child_word() -> String {
    apart(|log| {
        for new in [true, false] {
            let _ = writeln!(log, "{}", if new { "clone3" } else { "clone" });
            let written = stack();
            put(written, 7);
            let read_only = sc(nr::MMAP, &[0, 4096, 1, 0x22, u64::MAX, 0]) as u64;
            for (what, word) in [("no page yet", stack()), ("a page to copy", written), ("a shared page", at(&page()[0])), ("read-only", read_only)] {
                let made = if new {
                    clone3(&Args { flags: CHILD_SETTID, child_tid: word, exit_signal: SIGCHLD as u64, ..Args::default() })
                } else {
                    clone(CHILD_SETTID | SIGCHLD as u64, 0, 0, word, 0)
                };
                if made == 0 { exit(u64::from(word_at(word) == gettid() as u32)); }
                let ended = wait(made as i32);
                let maker = word_at(word);
                let _ = writeln!(log, "{what}: {ended}, its maker has {}", if i64::from(maker) == made { "it too".into() } else { maker.to_string() });
            }
        }
    })
}

/// The C library's threads, where a filter of seccomp(2) answers ENOSYS for clone3, and where one answers EINVAL for
/// clone too.
fn without_clone3() -> String {
    without(false) + &without(true)
}

fn without(clone_too: bool) -> String {
    apart(|log| {
        // Load the call's number, go to the last line if it is clone3's, to the one before if it is clone's, or let the
        // call run. The two return an errno.
        const RUN: u64 = 0x06 | 0x7fff_0000 << 32;
        let refuse = |errno: u64| 0x06 | (0x0005_0000 | errno) << 32;
        let of_clone = if clone_too { refuse(22) } else { RUN };
        let filter: [u64; 6] = [0x20, 0x15 | 3 << 16 | CLONE3 << 32, 0x15 | 1 << 16 | nr::CLONE << 32, RUN, of_clone, refuse(38)];
        let program = [filter.len() as u64, filter.as_ptr() as u64];
        let _ = writeln!(log, "{} {}", errno(sc(nr::PRCTL, &[38, 1, 0, 0, 0])), errno(sc(nr::SECCOMP, &[1, 0, program.as_ptr() as u64])));
        let _ = writeln!(log, "clone3 {}", errno(clone3(&Args { exit_signal: SIGCHLD as u64, ..Args::default() })));
        if clone_too { let _ = writeln!(log, "clone {}", errno(clone(SIGCHLD as u64, 0, 0, 0, 0))); }
        for word in [5, 6] {
            let made = std::thread::Builder::new().spawn(move || (word, getpid() != gettid()));
            let _ = writeln!(log, "a thread gave {:?}", made.map(|thread| thread.join().ok()).ok());
        }
    })
}

fn readable(fd: u32) -> bool {
    let poll = [u64::from(fd) | 1 << 32];
    let time = [0u64, 0];
    sc(nr::PPOLL, &[poll.as_ptr() as u64, 1, time.as_ptr() as u64, 0, 0]) == 1
}
/// waitid(P_PIDFD) for an exit: its result, and the si_code and si_status it gave.
fn waitid(fd: u32, options: u64) -> String {
    let mut info = [0i32; 32];
    let result = sc(nr::WAITID, &[3, u64::from(fd), info.as_mut_ptr() as u64, options, 0]);
    if result < 0 { errno(result) } else { format!("signal {} code {} status {}", info[0], info[2], info[6]) }
}

fn pidfd() -> String {
    let mut log = String::new();
    for new in [true, false] {
        let _ = writeln!(log, "{}", if new { "clone3" } else { "clone" });
        log += &apart(|log| {
            let page = page();
            let flags = PIDFD | FILES;
            let made = if new {
                clone3(&Args { flags, pidfd: at(&page[1]), exit_signal: SIGCHLD as u64, ..Args::default() })
            } else {
                clone(flags | SIGCHLD as u64, 0, at(&page[1]), 0, 0)
            };
            if made == 0 {
                while page[20].load(SeqCst) == 0 { sleep_ms(1); }
                exit(9);
            }
            let fd = page[1].load(SeqCst);
            let _ = writeln!(log, "made {}, close-on-exec {}", made > 0, sc(nr::FCNTL, &[u64::from(fd), 1, 0]) == 1);
            let _ = writeln!(log, "ended {}", readable(fd));
            page[20].store(1, SeqCst);
            let _ = writeln!(log, "ends {}", within(|| readable(fd)));
            let _ = writeln!(log, "waitid {}", waitid(fd, WEXITED));
            let _ = writeln!(log, "again {}", waitid(fd, WEXITED));
            sc(nr::CLOSE, &[u64::from(fd)]);
            // A thread's names the thread.
            page[20].store(0, SeqCst);
            page[2].store(1, SeqCst);
            let made = start(new, Args { flags: A_THREAD | PIDFD | CHILD_CLEARTID, pidfd: at(&page[1]), child_tid: at(&page[2]), ..Args::default() }, itself, at(&page[0]));
            let fd = page[1].load(SeqCst);
            let _ = writeln!(log, "a thread's {}, ended {}", made > 0, readable(fd));
            let _ = writeln!(log, "waitid {}", waitid(fd, WEXITED | WNOHANG));
            page[20].store(1, SeqCst);
            let _ = writeln!(log, "ends {} {}", joined(&page[2]), within(|| readable(fd)));
        });
    }
    // A child on a copy has neither the descriptor nor its number.
    log += &apart(|log| {
        let next = sc(nr::FCNTL, &[1, 0, 0]) as u64;
        sc(nr::CLOSE, &[next]);
        for new in [true, false] {
            let word = stack();
            put(word, 77);
            let made = if new {
                clone3(&Args { flags: PIDFD, pidfd: word, exit_signal: SIGCHLD as u64, ..Args::default() })
            } else {
                clone(PIDFD | SIGCHLD as u64, 0, word, 0, 0)
            };
            if made == 0 {
                let closed = sc(nr::FCNTL, &[next, 1, 0]) == -9;
                let own = sc(nr::FCNTL, &[1, 0, 0]) as u64 == next;
                exit(u64::from(word_at(word) == 77) | u64::from(closed) << 1 | u64::from(own) << 2);
            }
            let _ = writeln!(log, "on a copy {}, its maker has the next {}", wait(made as i32), u64::from(word_at(word)) == next);
            sc(nr::CLOSE, &[next]);
        }
    });
    // A refused call leaves no descriptor: the next free number stays free. It
    // need not follow the first child's, as the runner may hold numbers above.
    log += &apart(|log| {
        let page = page();
        let first = clone(PIDFD | SIGCHLD as u64, 0, at(&page[1]), 0, 0);
        if first == 0 { exit(0) }
        let _ = writeln!(log, "{}", wait(first as i32));
        let next = sc(nr::FCNTL, &[1, 0, 0]) as u64;
        sc(nr::CLOSE, &[next]);
        let refused = clone3(&Args { flags: PIDFD, pidfd: 8, exit_signal: SIGCHLD as u64, ..Args::default() });
        let _ = writeln!(log, "refused {}", errno(refused));
        let second = clone(PIDFD | SIGCHLD as u64, 0, at(&page[2]), 0, 0);
        if second == 0 { exit(0) }
        let _ = writeln!(log, "{}, the next descriptor {}", wait(second as i32), u64::from(page[2].load(SeqCst)) == next);
    });
    log
}

fn set_tid() -> String {
    apart(|log| {
        let word = page();
        let ok = Args { exit_signal: SIGCHLD as u64, set_tid: at(&word[0]), set_tid_size: 1, ..Args::default() };
        // A number far past those in use.
        let far = getpid() + 4000;
        word[0].store(far as u32, SeqCst);
        let made = clone3(&ok);
        if made == 0 { exit(u64::from(getpid() == far)) }
        let _ = writeln!(log, "the number it asked for {}, {}", made == i64::from(far), wait(made as i32));
        word[0].store(getpid() as u32, SeqCst);
        let _ = writeln!(log, "one in use {}", outcome(clone3(&ok)));
        word[0].store(1, SeqCst);
        let _ = writeln!(log, "1 {}", outcome(clone3(&ok)));
        word[0].store(u32::MAX, SeqCst);
        let _ = writeln!(log, "-1 {}", outcome(clone3(&ok)));
        word[0].store(1 << 30, SeqCst);
        let _ = writeln!(log, "2^30 {}", outcome(clone3(&ok)));
        // The next numbers go on where they were.
        let next = child(SIGCHLD as u64, || 0);
        let _ = writeln!(log, "the next is below {}", next < far);
        wait(next);
        // For a thread too.
        word[0].store(far as u32 + 1, SeqCst);
        word[2].store(1, SeqCst);
        let made = start(true, Args { flags: A_THREAD | CHILD_CLEARTID, child_tid: at(&word[2]), exit_signal: 0, ..ok }, nothing, 0);
        let _ = writeln!(log, "a thread's {} {}", made == i64::from(far) + 1, joined(&word[2]));
        sc(nr::SETRESUID, &[1000, 1000, 1000]);
        word[0].store(far as u32 + 2, SeqCst);
        let _ = writeln!(log, "without privilege {}", errno(clone3(&ok)));
    })
}

fn exit_signals() -> String {
    apart(|log| {
        // Blocked, so that they can be counted.
        let mask = 1u64 << (SIGUSR1 - 1) | 1 << (SIGCHLD - 1);
        sc(nr::SIGPROCMASK, &[0, &raw const mask as u64, 0, 8]);
        let taken = |log: &mut String| {
            let mut info = [0i32; 32];
            let time = [0u64, 0];
            let mut any = false;
            loop {
                let got = sc(nr::SIGTIMEDWAIT, &[&raw const mask as u64, info.as_mut_ptr() as u64, time.as_ptr() as u64, 8]);
                if got < 0 { break; }
                any = true;
                let _ = writeln!(log, "  signal {got} code {} status {}", info[2], info[6]);
            }
            if !any { let _ = writeln!(log, "  no signal"); }
        };
        for signal in [SIGCHLD, 0, SIGUSR1] {
            let _ = writeln!(log, "exit signal {signal}");
            let pid = child(signal as u64, || 5);
            // Its end, before any wait for it.
            let ended = within(|| { let (got, _) = wait_as(pid, WALL | WNOHANG | 0x0100_0000); got != 0 });
            let _ = ended;
            sleep_ms(100);
            let _ = writeln!(log, "  /proc has {}", proc_exit_signal(pid));
            let plain = wait_as(pid, WNOHANG);
            let _ = writeln!(log, "  wait {}", if plain.0 > 0 { status_text(plain.1) } else { errno(plain.0) });
            let clones = wait_as(pid, WNOHANG | WCLONE);
            let _ = writeln!(log, "  __WCLONE {}", if clones.0 > 0 { status_text(clones.1) } else { errno(clones.0) });
            let all = wait_as(pid, WNOHANG | WALL);
            let _ = writeln!(log, "  __WALL {}", if all.0 > 0 { status_text(all.1) } else { errno(all.0) });
            taken(log);
        }
        // An exec makes it SIGCHLD.
        let _ = writeln!(log, "after exec");
        let pid = child(SIGUSR1 as u64, || {
            let path = c"/bin/true";
            let args = [path.as_ptr() as u64, 0];
            let none = [0u64];
            sc(nr::EXECVE, &[path.as_ptr() as u64, args.as_ptr() as u64, none.as_ptr() as u64]);
            99
        });
        within(|| proc_exit_signal(pid) == "17");
        let (got, status) = wait_as(pid, 0);
        let _ = writeln!(log, "  wait {}", if got > 0 { status_text(status) } else { errno(got) });
        let (got, status) = wait_as(pid, WALL);
        if got > 0 { let _ = writeln!(log, "  __WALL {}", status_text(status)); }
        taken(log);
    })
}
/// Field 38 of /proc/PID/stat (proc_pid_stat(5)).
fn proc_exit_signal(pid: i32) -> String {
    let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return "no file".into() };
    let rest = text.rsplit_once(") ").map_or("", |(_, rest)| rest);
    rest.split(' ').nth(38 - 3).unwrap_or("nothing").into()
}

fn parent() -> String {
    apart(|log| {
        let page = page();
        let me = getpid();
        let made = child(SIGCHLD as u64, || {
            // The new one's parent is this one's.
            let made = clone(PARENT | SIGUSR2 as u64, 0, 0, 0, 0);
            if made == 0 {
                page[1].store(sc(nr::GETPPID, &[]) as u32, SeqCst);
                exit(6);
            }
            page[2].store(made as u32, SeqCst);
            let mine = wait_as(made as i32, WALL).0;
            page[3].store(mine.unsigned_abs() as u32, SeqCst);
            let made = clone3(&Args { flags: PARENT, ..Args::default() });
            if made == 0 { exit(7) }
            page[4].store(made as u32, SeqCst);
            0
        });
        let _ = writeln!(log, "{}", wait(made));
        let word = |i: usize| page[i].load(SeqCst) as i32;
        // Its end is told with its maker's signal, so a plain wait finds it.
        let (got, status) = wait_as(word(2), 0);
        let _ = writeln!(log, "clone: {} {}, its parent {}, the maker's wait {}", got == i64::from(word(2)), status_text(status), word(1) == me, errno(-i64::from(word(3))));
        let (got, status) = wait_as(word(4), 0);
        let _ = writeln!(log, "clone3: {} {}", got == i64::from(word(4)), status_text(status));
    })
}

static CAUGHT: AtomicI32 = AtomicI32::new(0);
extern "C" fn caught(signal: i32) { CAUGHT.store(signal, SeqCst); }
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(".globl clone_cases_restorer", "clone_cases_restorer:", "mov eax, 15", "syscall");
/// struct sigaction as the kernel takes it.
fn set_action(signal: i32, handler: u64) {
    #[cfg(target_arch = "aarch64")]
    let action = [handler, 0, 0, 0];
    #[cfg(target_arch = "x86_64")]
    let action = {
        extern "C" { fn clone_cases_restorer(); }
        [handler, 0x0400_0000, clone_cases_restorer as *const () as u64, 0]
    };
    assert_eq!(sc(nr::SIGACTION, &[signal as u64, action.as_ptr() as u64, 0, 8]), 0);
}
fn action(signal: i32) -> &'static str {
    let mut old = [0u64; 4];
    sc(nr::SIGACTION, &[signal as u64, 0, old.as_mut_ptr() as u64, 8]);
    match old[0] { 0 => "default", 1 => "ignored", _ => "caught" }
}

fn signals() -> String {
    apart(|log| {
        let page = page();
        set_action(SIGUSR1, caught as *const () as u64);
        set_action(SIGUSR2, 1);
        let number = |name: &str| match name { "default" => 1, "ignored" => 2, _ => 3 };
        for flags in [0, CLEAR_SIGHAND] {
            let made = clone3(&Args { flags, exit_signal: SIGCHLD as u64, ..Args::default() });
            if made == 0 { exit(number(action(SIGUSR1)) * 10 + number(action(SIGUSR2))) }
            let _ = writeln!(log, "{}: {}", if flags == 0 { "copied" } else { "CLEAR_SIGHAND" }, wait(made as i32));
        }
        let _ = writeln!(log, "its maker's {} {}", action(SIGUSR1), action(SIGUSR2));
        // A thread's stack for signals is not its maker's, and its mask is.
        let own = stack();
        let alternate = [own, 0, STACK];
        sc(nr::SIGALTSTACK, &[alternate.as_ptr() as u64, 0]);
        let mask = 1u64 << (SIGUSR2 - 1);
        sc(nr::SIGPROCMASK, &[0, &raw const mask as u64, 0, 8]);
        extern "C" fn look(word: u64) {
            // SAFETY: the page the starter made.
            let page = unsafe { core::slice::from_raw_parts(word as *const AtomicU32, 1024) };
            let mut old = [0u64; 3];
            sc(nr::SIGALTSTACK, &[0, old.as_mut_ptr() as u64]);
            page[5].store(old[1] as u32, SeqCst);
            let mut mask = 0u64;
            sc(nr::SIGPROCMASK, &[0, 0, &raw mut mask as u64, 8]);
            page[6].store(mask as u32, SeqCst);
        }
        for (what, flags, signal) in [("a thread", A_THREAD, 0), ("a child of vfork", VM | VFORK, SIGCHLD), ("a child on this memory", VM, SIGCHLD)] {
            page[2].store(1, SeqCst);
            let made = start(true, Args { flags: flags | CHILD_CLEARTID, child_tid: at(&page[2]), exit_signal: signal as u64, ..Args::default() }, look, at(&page[0]));
            joined(&page[2]);
            let _ = writeln!(log, "{what}: no stack for signals {}, the mask {}", page[5].load(SeqCst) == 2, u64::from(page[6].load(SeqCst)) == mask);
            if signal != 0 { let _ = writeln!(log, "{}", wait(made as i32)); }
        }
        // A handler set in a thread is its process's, and in a child on the same memory with CLONE_SIGHAND too.
        extern "C" fn set(_: u64) { set_action(SIGUSR2, caught as *const () as u64); }
        for (what, flags) in [("without SIGHAND", VM), ("with SIGHAND", VM | SIGHAND)] {
            page[2].store(1, SeqCst);
            let made = start(true, Args { flags: flags | CHILD_CLEARTID, child_tid: at(&page[2]), exit_signal: SIGCHLD as u64, ..Args::default() }, set, 0);
            let _ = writeln!(log, "{what}: {}, {}", wait(made as i32), action(SIGUSR2));
        }
    })
}

fn shared_memory() -> String {
    apart(|log| {
        let page = page();
        page[2].store(1, SeqCst);
        // Neither a thread nor a child of vfork: a process of its own on this memory.
        let made = start(true, Args { flags: VM | CHILD_SETTID | CHILD_CLEARTID | PARENT_SETTID, child_tid: at(&page[2]),
            parent_tid: at(&page[1]), exit_signal: SIGCHLD as u64, ..Args::default() }, itself, at(&page[0]));
        let _ = writeln!(log, "goes on beside its maker {}", within(|| page[16].load(SeqCst) != 0));
        let word = |i: usize| i64::from(page[i].load(SeqCst));
        let _ = writeln!(log, "getpid {}, getppid {}, gettid {}", word(11) == made, word(12) == i64::from(getpid()), word(10) == made);
        let _ = writeln!(log, "words {} {}", word(1) == made, word(13) == made);
        page[20].store(1, SeqCst);
        let _ = writeln!(log, "{}, cleared {}", wait(made as i32), joined(&page[2]));
        // Its memory is its maker's.
        static SHARED: AtomicU64 = AtomicU64::new(0);
        extern "C" fn write(word: u64) { SHARED.store(word, SeqCst); }
        let made = start(false, Args { flags: VM, exit_signal: SIGCHLD as u64, ..Args::default() }, write, 77);
        let _ = writeln!(log, "{} {}", wait(made as i32), SHARED.load(SeqCst));
        // Killed, it takes only itself.
        page[20].store(0, SeqCst);
        page[16].store(0, SeqCst);
        let made = start(true, Args { flags: VM, exit_signal: SIGCHLD as u64, ..Args::default() }, itself, at(&page[0]));
        within(|| page[16].load(SeqCst) != 0);
        sc(nr::KILL, &[made as u64, SIGKILL as u64]);
        let _ = writeln!(log, "{}", wait(made as i32));
    })
}

fn vfork_forms() -> String {
    apart(|log| {
        let page = page();
        extern "C" fn slow(word: u64) {
            sleep_ms(200);
            // SAFETY: the page the starter made.
            unsafe { &*(word as *const AtomicU32) }.store(1, SeqCst);
        }
        for (what, flags, signal) in [
            ("on its maker's memory", VM | VFORK, SIGCHLD),
            ("a thread", A_THREAD | VFORK, 0),
        ] {
            page[1].store(0, SeqCst);
            let made = start(true, Args { flags, exit_signal: signal as u64, ..Args::default() }, slow, at(&page[1]));
            let _ = writeln!(log, "{what}: its maker waited {}", page[1].load(SeqCst) == 1);
            if signal != 0 { let _ = writeln!(log, "{}", wait(made as i32)); }
        }
        // A copy of the memory: the maker waits all the same.
        page[1].store(0, SeqCst);
        let made = clone(VFORK | SIGCHLD as u64, 0, 0, 0, 0);
        if made == 0 { slow(at(&page[1])); exit(3) }
        let _ = writeln!(log, "on a copy: its maker waited {}", page[1].load(SeqCst) == 1);
        let _ = writeln!(log, "{}", wait(made as i32));
        page[1].store(0, SeqCst);
        let made = clone(VFORK | SIGCHLD as u64, 0, 0, 0, 0);
        if made == 0 {
            let path = c"/bin/sleep";
            let args = [path.as_ptr() as u64, c"0.5".as_ptr() as u64, 0];
            let none = [0u64];
            sc(nr::EXECVE, &[path.as_ptr() as u64, args.as_ptr() as u64, none.as_ptr() as u64]);
            exit(99);
        }
        let _ = writeln!(log, "and until an exec {}", wait_as(made as i32, WNOHANG).0 == 0);
        let _ = writeln!(log, "{}", wait(made as i32));
    })
}

fn tid_address() -> String {
    apart(|log| {
        let page = page();
        let _ = writeln!(log, "it gives gettid {}", sc(nr::SET_TID_ADDRESS, &[at(&page[1])]) == i64::from(gettid()));
        let _ = writeln!(log, "at 1 {}", sc(nr::SET_TID_ADDRESS, &[1]) == i64::from(gettid()));
        sc(nr::SET_TID_ADDRESS, &[0]);
        // In a thread it takes the place of clone's.
        extern "C" fn another(word: u64) { sc(nr::SET_TID_ADDRESS, &[word]); }
        page[1].store(5, SeqCst);
        page[2].store(5, SeqCst);
        let made = start(true, Args { flags: A_THREAD | CHILD_CLEARTID, child_tid: at(&page[2]), ..Args::default() }, another, at(&page[1]));
        let _ = writeln!(log, "the thread's own {} {}, clone's {}", made > 0, joined(&page[1]), page[2].load(SeqCst));
        // The last user of its memory: a process of its own.
        page[1].store(5, SeqCst);
        let pid = child(SIGCHLD as u64, || { sc(nr::SET_TID_ADDRESS, &[at(&page[1])]); 0 });
        let _ = writeln!(log, "{}, a process's {}", wait(pid), page[1].load(SeqCst));
        page[1].store(5, SeqCst);
        let made = clone(CHILD_CLEARTID | SIGCHLD as u64, 0, 0, at(&page[1]), 0);
        if made == 0 { exit(0) }
        let _ = writeln!(log, "{}, by clone {}", wait(made as i32), page[1].load(SeqCst));
    })
}

/// struct robust_list_head, and entries that hold their lock word 8 bytes after their link.
#[repr(C)]
struct Head {
    first: u64,
    offset: i64,
    pending: u64,
}
const HEAD: u64 = 24;
const WAITERS: u32 = 0x8000_0000;
const DIED: u32 = 0x4000_0000;

fn robust_list() -> String {
    apart(|log| {
        let mut head = Head { first: 0, offset: 8, pending: 0 };
        let me = &raw mut head as u64;
        put(me, me);
        for size in [0, 12, 23, 24, 25] {
            let _ = writeln!(log, "{size} bytes: {}", errno(sc(nr::SET_ROBUST_LIST, &[me, size])));
        }
        let (mut got, mut size) = (0u64, 0u64);
        let get = |pid: i32, got: &mut u64, size: &mut u64| sc(nr::GET_ROBUST_LIST, &[pid as u64, got as *mut u64 as u64, size as *mut u64 as u64]);
        let _ = writeln!(log, "its own {} {} {size}", errno(get(0, &mut got, &mut size)), got == me);
        let _ = writeln!(log, "by its number {} {}", errno(get(getpid(), &mut got, &mut size)), got == me);
        let _ = writeln!(log, "nobody's {}", errno(get(0x3fff_fff0, &mut got, &mut size)));
        let _ = writeln!(log, "at 8 {}", errno(sc(nr::GET_ROBUST_LIST, &[0, 8, &raw mut size as u64])));
        // Not mapped: taken, and read only at the end.
        let _ = writeln!(log, "a head at 8 {}", errno(sc(nr::SET_ROBUST_LIST, &[8, HEAD])));
        // A child has none.
        sc(nr::SET_ROBUST_LIST, &[me, HEAD]);
        let pid = child(SIGCHLD as u64, || {
            let (mut got, mut size) = (1u64, 0u64);
            get(0, &mut got, &mut size);
            u64::from(got == 0)
        });
        let _ = writeln!(log, "a child has none: {}", wait(pid));
        // Another user's.
        let target = child(SIGCHLD as u64, || { sleep_ms(3000); 0 });
        let pid = child(SIGCHLD as u64, || {
            sc(nr::SETRESUID, &[1000, 1000, 1000]);
            let (mut got, mut size) = (1u64, 0u64);
            get(target, &mut got, &mut size).unsigned_abs()
        });
        let _ = writeln!(log, "another user's: {}", wait(pid));
        sc(nr::KILL, &[target as u64, SIGKILL as u64]);
        wait(target);
    })
}

/// A list of a thread on `page` from word 100 on: the head, then entries of two words of 64 bits each.
fn entry(page: &[AtomicU32], index: usize) -> u64 { at(&page[200 + index * 4]) }
fn lock(page: &[AtomicU32], index: usize) -> &AtomicU32 { &page[200 + index * 4 + 2] }
fn put(address: u64, value: u64) {
    // SAFETY: an aligned word of the shared page.
    unsafe { (address as *mut u64).write_volatile(value) }
}
/// Hold locks 0, 1, and 2 on the list, and 3 as the one that is being taken; 4 is another thread's.
fn hold(page: &[AtomicU32]) {
    let head = at(&page[100]);
    let me = gettid() as u32;
    lock(page, 0).store(me, SeqCst);
    lock(page, 1).store(me | WAITERS, SeqCst);
    lock(page, 2).store(me | DIED, SeqCst);
    lock(page, 3).store(me, SeqCst);
    lock(page, 4).store(me + 100_000, SeqCst);
    lock(page, 5).store(me, SeqCst);
    put(entry(page, 0), entry(page, 1));
    put(entry(page, 1), entry(page, 4));
    put(entry(page, 4), entry(page, 2));
    put(entry(page, 2), head);
    put(head, entry(page, 0));
    put(head + 8, 8);
    put(head + 16, entry(page, 3));
    assert_eq!(sc(nr::SET_ROBUST_LIST, &[head, HEAD]), 0);
}
fn locks(page: &[AtomicU32]) -> String {
    let mut text = String::new();
    for index in 0..6 {
        let word = lock(page, index).load(SeqCst);
        let _ = write!(text, "{}{}{}{}", if index == 0 { "" } else { ", " },
            if word & 0x3fff_ffff != 0 { "held" } else { "free" },
            if word & WAITERS != 0 { " waiters" } else { "" }, if word & DIED != 0 { " died" } else { "" });
    }
    text
}
extern "C" fn holder(word: u64) {
    // SAFETY: the page the starter made.
    let page = unsafe { core::slice::from_raw_parts(word as *const AtomicU32, 1024) };
    hold(page);
    page[30].store(1, SeqCst);
    while page[31].load(SeqCst) == 0 { sleep_ms(1); }
}

fn run_true() {
    let path = c"/bin/true";
    let args = [path.as_ptr() as u64, 0];
    let none = [0u64];
    sc(nr::EXECVE, &[path.as_ptr() as u64, args.as_ptr() as u64, none.as_ptr() as u64]);
}

fn robust_ends() -> String {
    apart(|log| {
        // A thread that ends, while another waits for lock 1.
        let words = page();
        extern "C" fn waiter(word: u64) {
            // SAFETY: the page the starter made.
            let page = unsafe { core::slice::from_raw_parts(word as *const AtomicU32, 1024) };
            let limit = [2u64, 0];
            let value = lock(page, 1).load(SeqCst);
            page[32].store(1, SeqCst);
            let got = sc(nr::FUTEX, &[at(lock(page, 1)), 0, u64::from(value), limit.as_ptr() as u64]);
            page[33].store(if got == 0 { 1 } else { got.unsigned_abs() as u32 }, SeqCst);
        }
        start(true, Args { flags: A_THREAD, ..Args::default() }, holder, at(&words[0]));
        within(|| words[30].load(SeqCst) == 1);
        words[2].store(1, SeqCst);
        start(true, Args { flags: A_THREAD | CHILD_CLEARTID, child_tid: at(&words[2]), ..Args::default() }, waiter, at(&words[0]));
        within(|| words[32].load(SeqCst) == 1);
        sleep_ms(100);
        words[31].store(1, SeqCst);
        joined(&words[2]);
        let _ = writeln!(log, "a thread's end: {}", locks(words));
        let _ = writeln!(log, "the waiter is woken {}", words[33].load(SeqCst) == 1);
        // One that ends between giving up the lock that it has as pending and waking a waiter.
        extern "C" fn half(word: u64) {
            // SAFETY: the page the starter made.
            let page = unsafe { core::slice::from_raw_parts(word as *const AtomicU32, 1024) };
            hold(page);
            lock(page, 1).store(0, SeqCst);
            put(at(&page[100]), at(&page[100]));
            put(at(&page[100]) + 16, entry(page, 1));
        }
        let words = page();
        lock(words, 1).store(9 | WAITERS, SeqCst);
        words[2].store(1, SeqCst);
        start(true, Args { flags: A_THREAD | CHILD_CLEARTID, child_tid: at(&words[2]), ..Args::default() }, waiter, at(&words[0]));
        within(|| words[32].load(SeqCst) == 1);
        sleep_ms(100);
        start(true, Args { flags: A_THREAD, ..Args::default() }, half, at(&words[0]));
        joined(&words[2]);
        let _ = writeln!(log, "a pending lock that is free: woken {}, {}", words[33].load(SeqCst) == 1, locks(words));
        // Another process: its exit, a signal, and an exec.
        for what in ["exits", "is killed", "runs a program", "has no memory at a link"] {
            let words = page();
            let pid = child(SIGCHLD as u64, || {
                hold(words);
                match what {
                    "is killed" => { sc(nr::KILL, &[getpid() as u64, SIGKILL as u64]); }
                    "runs a program" => run_true(),
                    "has no memory at a link" => put(entry(words, 1), 8),
                    _ => {}
                }
                0
            });
            let _ = writeln!(log, "a process {what}: {}, {}", wait(pid), locks(words));
        }
        // A thread that is not its process's first: the process goes on with the first one's number.
        extern "C" fn second(word: u64) {
            // SAFETY: the page the starter made.
            hold(unsafe { core::slice::from_raw_parts(word as *const AtomicU32, 1024) });
            run_true();
        }
        let words = page();
        let pid = child(SIGCHLD as u64, || {
            start(true, Args { flags: A_THREAD, ..Args::default() }, second, at(&words[0]));
            sleep_ms(5000);
            1
        });
        let _ = writeln!(log, "a second thread runs a program: {}, {}", wait(pid), locks(words));
        // A list that never comes back to its head ends nothing but the walk.
        let words = page();
        let pid = child(SIGCHLD as u64, || { hold(words); put(entry(words, 2), entry(words, 0)); 0 });
        let _ = writeln!(log, "a ring without the head: {}, {}", wait(pid), locks(words));
    })
}

fn library_calls() -> String {
    apart(|log| {
        let query = sc(nr::MEMBARRIER, &[0, 0, 0]);
        // MEMBARRIER_CMD_GLOBAL, PRIVATE_EXPEDITED, and its registration.
        let _ = writeln!(log, "membarrier has {} {} {}", query & 1 != 0, query & 8 != 0, query & 16 != 0);
        let _ = writeln!(log, "private before it is registered {}", errno(sc(nr::MEMBARRIER, &[8, 0, 0])));
        let _ = writeln!(log, "registered {}, private {}", errno(sc(nr::MEMBARRIER, &[16, 0, 0])), errno(sc(nr::MEMBARRIER, &[8, 0, 0])));
        let _ = writeln!(log, "global {}", errno(sc(nr::MEMBARRIER, &[1, 0, 0])));
        let _ = writeln!(log, "with a flag {}, two commands {}, none {}", errno(sc(nr::MEMBARRIER, &[8, 2, 0])),
            errno(sc(nr::MEMBARRIER, &[9, 0, 0])), errno(sc(nr::MEMBARRIER, &[1 << 30, 0, 0])));
        // futex(2), private and with a bitset.
        let word = AtomicU32::new(3);
        let futex = |op: u64, value: u64, time: u64, bits: u64| sc(nr::FUTEX, &[at(&word), op, value, time, 0, bits]);
        let _ = writeln!(log, "wait private {}, with a bitset {}, none {}", errno(futex(128, 4, 0, 0)), errno(futex(128 | 9, 4, 0, 1)), errno(futex(128 | 9, 3, 0, 0)));
        let past = [0u64, 1];
        let _ = writeln!(log, "until a time {} {}", errno(futex(128 | 9, 3, past.as_ptr() as u64, 0xffff_ffff)), errno(futex(128 | 256 | 9, 3, past.as_ptr() as u64, 0xffff_ffff)));
        let _ = writeln!(log, "wake nobody {} {}", errno(futex(129, 1, 0, 0)), errno(futex(128 | 10, 1, 0, 1)));
        // madvise(2), as a library gives back a stack.
        let low = stack();
        // SAFETY: the mapping `stack` just made.
        unsafe { (low as *mut u64).write_volatile(5) };
        let freed = sc(nr::MADVISE, &[low, STACK - 4096, 4]);
        // SAFETY: as above.
        let _ = writeln!(log, "MADV_DONTNEED {} {}", errno(freed), unsafe { (low as *const u64).read_volatile() });
        // prctl(2)'s numbers for the child subreaper, and one that is none.
        let mut on = 7i32;
        let _ = writeln!(log, "subreaper {} {} {on}", errno(sc(nr::PRCTL, &[36, 1])), errno(sc(nr::PRCTL, &[37, &raw mut on as u64])));
        let _ = writeln!(log, "an option that is none {}", errno(sc(nr::PRCTL, &[0x4000_0000, 0, 0, 0, 0])));
        let orphan = page();
        let made = child(SIGCHLD as u64, || {
            let pid = child(SIGCHLD as u64, || { sleep_ms(100); 4 });
            orphan[0].store(pid as u32, SeqCst);
            0
        });
        let _ = writeln!(log, "{}, its orphan {}", wait(made), wait(orphan[0].load(SeqCst) as i32));
    })
}
