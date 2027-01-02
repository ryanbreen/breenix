//! Seccomp filter cases for the users suite (K51, `docs/users/seccomp.md`).
//! Structures and operations are seccomp(2)'s, and the numbers the rust-lang
//! libc crate's. Each case installs its filters in processes of its own.
use super::suite_sched_needs::{cat_after_exec, in_child, read_text};
use super::{as_account, exec, ok, read_all, refused, sc, wait, want, with_thread, Checked, A, EACCES, SIGKILL};
use breenix_suite::suite::CaseResult;
use libbreenix::io;
use libbreenix::process::{self, ForkResult, PR_GET_NO_NEW_PRIVS, PR_GET_SECCOMP, PR_SET_NO_NEW_PRIVS, PR_SET_SECCOMP};
use libbreenix::signal::{sigaction, Sigaction};
use libbreenix::syscall::nr;
use std::time::{Duration, Instant};

const ENOMEM: i64 = 12;
const EFAULT: i64 = 14;
const EINVAL: i64 = 22;
const EOPNOTSUPP: i64 = 95;
const EBADF: i64 = 9;
const ESRCH: i64 = 3;
const SIGSYS: i32 = 31;

/// seccomp(2)'s operations and filter flags.
const SET_MODE_STRICT: u64 = 0;
const SET_MODE_FILTER: u64 = 1;
const GET_ACTION_AVAIL: u64 = 2;
const GET_NOTIF_SIZES: u64 = 3;
const FLAG_SPEC_ALLOW: u64 = 4;
const FLAG_TSYNC: u64 = 1;
const FLAG_TSYNC_ESRCH: u64 = 16;
/// LOG, NEW_LISTENER, and WAIT_KILLABLE_RECV.
const STUB_FLAGS: [u64; 3] = [2, 8, 32];

/// SECCOMP_RET_*.
const KILL_PROCESS: u32 = 0x8000_0000;
const KILL_THREAD: u32 = 0;
const TRAP: u32 = 0x0003_0000;
const ERRNO: u32 = 0x0005_0000;
const USER_NOTIF: u32 = 0x7fc0_0000;
const TRACE: u32 = 0x7ff0_0000;
const LOG: u32 = 0x7ffc_0000;
const ALLOW: u32 = 0x7fff_0000;

/// struct sock_filter, and struct sock_fprog.
#[repr(C)]
#[derive(Clone, Copy)]
struct Insn { code: u16, jt: u8, jf: u8, k: u32 }
#[repr(C)]
struct Program { len: u16, insns: *const Insn }

/// The instructions the cases use: load a word of the call, compare A with a
/// constant, jump, and return.
const LD: u16 = 0x20;
const AND: u16 = 0x54;
const OR: u16 = 0x44;
const JA: u16 = 0x05;
const JEQ: u16 = 0x15;
const RET: u16 = 0x06;
const RET_A: u16 = 0x16;
const fn insn(code: u16, k: u32) -> Insn { Insn { code, jt: 0, jf: 0, k } }
/// Go on when A is `k`; otherwise skip `skip` instructions.
const fn unless(k: u32, skip: u8) -> Insn { Insn { code: JEQ, jt: 0, jf: skip, k } }

/// Answer system call `number` with `value`, and let the others run.
fn on(number: u64, value: u32) -> [Insn; 4] {
    [insn(LD, 0), unless(number as u32, 1), insn(RET, value), insn(RET, ALLOW)]
}

fn seccomp(operation: u64, flags: u64, args: u64) -> i64 { sc(nr::SECCOMP, &[operation, flags, args]) }

fn install_with(flags: u64, insns: &[Insn]) -> i64 {
    let program = Program { len: insns.len() as u16, insns: insns.as_ptr() };
    seccomp(SET_MODE_FILTER, flags, &program as *const Program as u64)
}
fn install(insns: &[Insn]) -> i64 { install_with(0, insns) }

fn prctl(option: i32, a: u64, b: u64) -> i64 { sc(nr::PRCTL, &[option as u64, a, b, 0, 0]) }
fn set_nnp() -> i64 { prctl(PR_SET_NO_NEW_PRIVS, 1, 0) }
fn mode() -> i64 { prctl(PR_GET_SECCOMP, 0, 0) }
fn getppid() -> i64 { sc(nr::GETPPID, &[]) }
fn available(action: u32) -> i64 { seccomp(GET_ACTION_AVAIL, 0, &action as *const u32 as u64) }

/// The mode and the count of filters a `/proc/<pid>/status` text reports.
fn reports(status: &str, mode: &str, filters: &str) -> Checked {
    for (key, expected) in [("Seccomp:\t", mode), ("Seccomp_filters:\t", filters)] {
        let got = status.lines().find_map(|line| line.strip_prefix(key));
        want(got == Some(expected), format!("status shows {key:?} as {got:?}, expected {expected}"))?;
    }
    Ok(())
}

/// A system call and the address after its instruction. x86-64 makes it with
/// `int 0x80`, the entry the C library does not use.
fn call_with_address(number: u64) -> (i64, u64) {
    let (result, address): (i64, u64);
    // SAFETY: the calls made with it take no arguments and touch no memory.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("lea {at}, [rip + 2f]", "int 0x80", "2:", at = out(reg) address,
            inlateout("rax") number as i64 => result, lateout("rcx") _, lateout("r11") _, options(nostack));
    }
    // SAFETY: as above.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("adr {at}, 2f", "svc #0", "2:", at = out(reg) address, in("x8") number,
            lateout("x0") result, options(nostack));
    }
    (result, address)
}

#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: u32 = 0xc000_00b7;

/// A refused call returns the filter's errno and does not run; what a filter
/// sees of a call; which of several filters decides; and what reports them.
pub(super) fn errno() -> CaseResult {
    as_account(Some(A), || {
        want(mode() == 0, format!("PR_GET_SECCOMP gave {} without a filter", mode()))?;
        reports(&read_text("/proc/self/status")?, "0", "0")?;
        for action in [KILL_PROCESS, KILL_THREAD, ERRNO, TRACE, ALLOW] {
            ok(&format!("GET_ACTION_AVAIL of {action:#x}"), available(action))?;
        }
        ok("PR_SET_NO_NEW_PRIVS", set_nnp())?;

        let parent = getppid();
        ok("a filter that refuses getppid", install(&on(nr::GETPPID, ERRNO | 77)))?;
        want(mode() == 2, format!("PR_GET_SECCOMP gave {} with a filter", mode()))?;
        refused("a filtered getppid", getppid(), 77)?;

        // An argument's two words, on a descriptor that is not open.
        let offset = 0x1_0000_0002u64;
        let seek = |offset: u64| sc(nr::LSEEK, &[u64::from(u32::MAX), offset, 0]);
        ok("a filter on an argument", install_with(FLAG_SPEC_ALLOW, &[
            insn(LD, 0), unless(nr::LSEEK as u32, 5),
            insn(LD, 24), unless(offset as u32, 3),
            insn(LD, 28), unless((offset >> 32) as u32, 1),
            insn(RET, ERRNO | 78), insn(RET, ALLOW),
        ]))?;
        refused("lseek with the filtered offset", seek(offset), 78)?;
        refused("lseek with another low word", seek(offset + 1), EBADF)?;
        refused("lseek with another high word", seek(2), EBADF)?;

        // The newest filter of several with the strictest action gives the
        // data, and a filter that allows a call does not undo a refusal.
        ok("a filter that allows", install(&on(nr::GETPPID, ALLOW)))?;
        refused("getppid under refuse, allow", getppid(), 77)?;
        ok("prctl's PR_SET_SECCOMP", {
            let insns = on(nr::GETPPID, ERRNO | 79);
            let program = Program { len: insns.len() as u16, insns: insns.as_ptr() };
            prctl(PR_SET_SECCOMP, 2, &program as *const Program as u64)
        })?;
        refused("getppid under two refusals", getppid(), 79)?;
        reports(&read_text("/proc/self/status")?, "2", "4")?;

        // The architecture and the address after the call.
        ok("a filter that returns the address", install(&[
            insn(LD, 4), unless(AUDIT_ARCH, 6),
            insn(LD, 0), unless(nr::GETPPID as u32, 4),
            insn(LD, 8), insn(AND, 0xfff), insn(OR, ERRNO), insn(RET_A, 0),
            insn(RET, ALLOW),
        ]))?;
        let (result, address) = call_with_address(nr::GETPPID);
        want(
            result == -((address & 0xfff) as i64),
            format!("a filter saw the call end at ..{:#x}, expected {address:#x}", -result),
        )?;
        want(parent > 0, "getppid gave no parent before the filter")
    })?;
    // A success that ran no call, and an errno the kernel uses inside: 512
    // reaches the program as it is and does not run the call again.
    for (value, expected) in [(0, 0), (512, -512), (0xffff, -4095)] {
        in_child(&format!("SECCOMP_RET_ERRNO with {value}"), || {
            if set_nnp() != 0 || install(&on(nr::GETPPID, ERRNO | value)) != 0 { return 1; }
            if getppid() != expected { 2 } else { 0 }
        })?;
    }
    // The refused call did not run: a pipe whose close was refused still works.
    in_child("a refused close", || {
        let Ok((r, w)) = io::pipe() else { return 1 };
        if set_nnp() != 0 || install(&on(nr::CLOSE, ERRNO | 80)) != 0 { return 2; }
        if [r, w].iter().any(|fd| sc(nr::CLOSE, &[fd.raw()]) != -80) { return 3; }
        let mut byte = [0u8; 1];
        if io::write(w, b"k").ok() != Some(1) || io::read(r, &mut byte).ok() != Some(1) || byte != *b"k" { 4 } else { 0 }
    })?;
    Ok(())
}

/// The status of a forked child that runs `f` and then exits 0.
fn status_of(f: impl FnOnce()) -> Result<i32, String> {
    match process::fork().map_err(|e| format!("fork: {e}"))? {
        ForkResult::Child => {
            f();
            process::exit(0)
        }
        ForkResult::Parent(child) => wait(child.raw() as i32),
    }
}

/// Refuse getppid with `value` and call it.
fn trip(value: u32) {
    if set_nnp() != 0 || install(&on(nr::GETPPID, value)) != 0 { process::exit(90) }
    getppid();
}

/// The kill actions: which threads they end, and the status the process
/// ends with.
pub(super) fn kill() -> CaseResult {
    let by_sigsys = |what: &str, status: i32| {
        want(status & 0x7f == SIGSYS, format!("{what}: expected a death by SIGSYS, got status {status:#x}"))
    };
    // An action the kernel does not have ends the process too.
    for value in [KILL_PROCESS, KILL_THREAD, TRAP, 0x0001_0000] {
        by_sigsys(&format!("action {value:#x}"), status_of(|| trip(value))?)?;
    }
    by_sigsys("SECCOMP_RET_KILL_PROCESS with SIGSYS ignored", status_of(|| {
        if sigaction(SIGSYS, Some(&Sigaction::ignore()), None).is_err() { process::exit(91) }
        trip(KILL_PROCESS)
    })?)?;
    // The strictest of two actions, whichever filter is newer.
    for (first, second) in [(KILL_PROCESS, ERRNO | 1), (ERRNO | 1, KILL_PROCESS)] {
        by_sigsys(&format!("filters {first:#x} and {second:#x}"), status_of(|| {
            if set_nnp() != 0 || install(&on(nr::GETPPID, first)) != 0 { process::exit(90) }
            trip(second)
        })?)?;
    }
    by_sigsys("SECCOMP_RET_KILL_PROCESS in a second thread", status_of(|| {
        let _ = std::thread::spawn(|| trip(KILL_PROCESS)).join();
        process::exit(92)
    })?)?;
    // SECCOMP_RET_KILL_THREAD in a second thread ends it alone.
    in_child("SECCOMP_RET_KILL_THREAD in a second thread", || {
        let threads = || read_text("/proc/self/status").ok()?.lines().find_map(|l| l.strip_prefix("Threads:\t")?.parse::<u32>().ok());
        let (tx, rx) = std::sync::mpsc::channel();
        // It is not joined, nor its channel waited on: a thread killed inside a
        // call does not unwind, so its sender stays open.
        core::mem::forget(std::thread::spawn(move || {
            trip(KILL_THREAD);
            let _ = tx.send(());
        }));
        let deadline = Instant::now() + Duration::from_secs(10);
        while threads() != Some(1) {
            if Instant::now() > deadline { return 2; }
            std::thread::sleep(Duration::from_millis(5));
        }
        if rx.try_recv().is_ok() { return 1; }
        if getppid() <= 0 { return 3; }
        0
    })?;
    Ok(())
}

/// The output and status of `program` run by a second thread that installed
/// `filter`: an exec from a thread that does not lead its process.
fn thread_exec(program: &'static str, args: &'static [&'static str], filter: [Insn; 4]) -> Result<(String, i32), String> {
    let (r, w) = io::pipe().map_err(|e| format!("pipe: {e}"))?;
    match process::fork().map_err(|e| format!("fork: {e}"))? {
        ForkResult::Child => {
            let _ = io::close(r);
            sc(nr::DUP3, &[w.raw(), 1, 0]);
            let _ = std::thread::spawn(move || {
                if set_nnp() == 0 && install(&filter) == 0 { exec(program, args, None); }
                process::exit(93)
            })
            .join();
            process::exit(94)
        }
        ForkResult::Parent(child) => {
            let _ = io::close(w);
            let out = read_all(r);
            let _ = io::close(r);
            Ok((String::from_utf8_lossy(&out).into_owned(), wait(child.raw() as i32)?))
        }
    }
}

/// `/proc/<pid>/status` of a program the calling thread spawns.
fn spawned_status() -> Result<String, String> {
    let argv = [b"sleep\0".as_ptr(), b"10\0".as_ptr(), core::ptr::null()];
    let spawned = process::spawnv(b"/bin/sleep\0", argv.as_ptr()).map_err(|e| format!("spawn /bin/sleep: {e}"))?.raw() as i32;
    let shown = read_text(&format!("/proc/{spawned}/status"));
    sc(nr::KILL, &[spawned as u64, SIGKILL as u64]);
    wait(spawned)?;
    shown
}

/// Fork, a new thread, spawn, and exec carry the filters; a thread's own
/// filter does not reach the threads that were there before it.
pub(super) fn inherit() -> CaseResult {
    as_account(Some(A), || {
        let (inside, below, spawned) = with_thread(|| {
            if set_nnp() != 0 || install(&on(nr::GETPPID, ERRNO | 77)) != 0 { return (0, 0, Err("no filter".into())); }
            (getppid(), std::thread::spawn(getppid).join().unwrap_or(0), spawned_status())
        }, || {})?;
        reports(&spawned?, "2", "1")?;
        refused("getppid in the thread with the filter", inside, 77)?;
        refused("getppid in a thread it started", below, 77)?;
        want(getppid() > 0 && mode() == 0, "a second thread's filter reached the first")?;

        let (status, code) = thread_exec("/bin/cat", &["cat", "/proc/self/status"], on(nr::GETPPID, ERRNO | 77))?;
        want(code == 0, format!("cat run by a thread with a filter ended with status {code:#x}"))?;
        reports(&status, "2", "1")?;
        let (_, code) = thread_exec("/bin/uname", &["uname"], on(nr::GETPPID, ERRNO | 77))?;
        want(code == 0, format!("uname ended with status {code:#x}"))?;
        let (out, code) = thread_exec("/bin/uname", &["uname"], on(nr::UNAME, ERRNO | 1))?;
        want(code & 0x7f == 0 && code != 0, format!("uname with its system call refused printed {out:?}, status {code:#x}"))?;

        ok("PR_SET_NO_NEW_PRIVS", set_nnp())?;
        ok("a filter that refuses getppid", install(&on(nr::GETPPID, ERRNO | 77)))?;
        in_child("a filter after fork", || {
            if getppid() != -77 { return 1; }
            // The child's own filter is not its parent's.
            if install(&on(nr::GETPPID, ERRNO | 78)) != 0 || getppid() != -78 { return 2; }
            0
        })?;
        refused("getppid after a child's own filter", getppid(), 77)?;
        reports(&cat_after_exec("/proc/self/status")?, "2", "1")?;
        reports(&spawned_status()?, "2", "1")
    })
}

/// What a thread says of itself: its number, its no_new_privs, its mode, and what
/// getppid gives.
type Seen = [i64; 4];

/// Threads that ran before a filter was installed: each installs `own` first, and
/// says what it has once `main` has run.
fn with_running<T>(own: &[Option<u32>], main: impl FnOnce(&[i64]) -> T) -> Result<(T, Vec<Seen>), String> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let threads: Vec<_> = own.iter().enumerate().map(|(at, &own)| {
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let ready = ready_tx.clone();
        let thread = std::thread::spawn(move || {
            let installed = own.map_or(0, |value| set_nnp() | install(&on(nr::GETPPID, value)));
            let tid = sc(nr::GETTID, &[]);
            let _ = ready.send((at, tid, installed));
            let _ = go_rx.recv();
            [tid, prctl(PR_GET_NO_NEW_PRIVS, 0, 0), mode(), getppid()]
        });
        (go_tx, thread)
    }).collect();
    let mut tids = vec![0; own.len()];
    for _ in own {
        let (at, tid, installed) = ready_rx.recv().map_err(|e| format!("a thread did not start: {e}"))?;
        want(installed == 0, format!("a thread's own filter gave {installed}"))?;
        tids[at] = tid;
    }
    let done = main(&tids);
    let mut seen = Vec::new();
    for (go, thread) in threads {
        let _ = go.send(());
        seen.push(thread.join().map_err(|_| String::from("a thread panicked"))?);
    }
    Ok((done, seen))
}

/// SECCOMP_FILTER_FLAG_TSYNC and its ESRCH, as Linux 7.0 answered a probe.
pub(super) fn tsync() -> CaseResult {
    as_account(Some(A), || {
        // A thread whose filter the caller does not have: no thread changes.
        let parent = getppid();
        let (answers, seen) = with_running(&[None, Some(ERRNO | 70)], |tids| {
            let filter = on(nr::GETPPID, ERRNO | 77);
            let refused = install_with(FLAG_TSYNC, &filter);
            (set_nnp(), refused, install_with(FLAG_TSYNC, &filter), install_with(FLAG_TSYNC | FLAG_TSYNC_ESRCH, &filter), mode(), tids[1])
        })?;
        let (nnp, without, named, esrch, left, other) = answers;
        ok("PR_SET_NO_NEW_PRIVS", nnp)?;
        refused("TSYNC without no_new_privs", without, EACCES)?;
        want(named == other, format!("TSYNC gave {named}, and the thread with a filter of its own is {other}"))?;
        refused("TSYNC with TSYNC_ESRCH", esrch, ESRCH)?;
        want(left == 0, "a TSYNC that failed left the caller a filter")?;
        want(seen[0][1..] == [0, 0, parent], format!("a TSYNC that failed changed a thread: {:?}", seen[0]))?;
        want(seen[1][1..] == [1, 2, -70], format!("a TSYNC that failed changed the other thread: {:?}", seen[1]))?;

        // Threads with the older of the caller's two filters, and a process that the
        // caller starts.
        ok("a filter of the caller's alone", install_with(FLAG_TSYNC_ESRCH, &on(nr::GETPPID, ERRNO | 76)))?;
        let (gave, seen) = with_running(&[None; 6], |_| install_with(FLAG_TSYNC | FLAG_SPEC_ALLOW, &on(nr::GETPPID, ERRNO | 77)))?;
        ok("TSYNC", gave)?;
        want(seen.iter().all(|seen| seen[1..] == [1, 2, -77]), format!("after TSYNC the threads have {seen:?}"))?;
        reports(&read_text("/proc/self/status")?, "2", "2")?;
        reports(&spawned_status()?, "2", "2")
    })?;
    // Threads that had none when the caller had none, among them one that forks
    // without an end: each child has the filters that its parent has by then.
    as_account(Some(A), || {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let forks = stop.clone();
        let forker = std::thread::spawn(move || {
            let mut done = 0;
            while !forks.load(std::sync::atomic::Ordering::Acquire) {
                // What the parent has after the fork, its child had at its start.
                let before = mode();
                let status = status_of(|| process::exit(if before == 2 && getppid() != -77 { 1 } else { 0 }))?;
                want(status == 0, format!("a child of a thread with a filter ended with status {status:#x}"))?;
                done += 1;
            }
            want(mode() == 2, "the thread that forks has no filter")?;
            let status = status_of(|| process::exit(if getppid() == -77 { 0 } else { 1 }))?;
            want(status == 0 && done > 0, format!("the last child ended with status {status:#x} after {done}"))
        });
        std::thread::sleep(Duration::from_millis(20));
        let nnp = set_nnp();
        let gave = install_with(FLAG_TSYNC, &on(nr::GETPPID, ERRNO | 77));
        std::thread::sleep(Duration::from_millis(20));
        stop.store(true, std::sync::atomic::Ordering::Release);
        let forked = forker.join().map_err(|_| String::from("the thread that forks panicked"))?;
        ok("PR_SET_NO_NEW_PRIVS", nnp)?;
        ok("TSYNC beside forks", gave)?;
        forked
    })?;
    // Root needs no no_new_privs, and then gives none.
    as_account(None, || {
        let (gave, seen) = with_running(&[None], |_| install_with(FLAG_TSYNC, &on(nr::GETPPID, ERRNO | 77)))?;
        ok("root's TSYNC", gave)?;
        want(seen[0][1..] == [0, 2, -77], format!("after root's TSYNC a thread has {:?}", seen[0]))
    })
}

/// Who may install a filter, and which error comes first.
pub(super) fn privilege() -> CaseResult {
    let allow = [insn(RET, ALLOW)];
    let bad = [insn(LD, 0)];
    as_account(Some(A), || {
        refused("a user's filter without no_new_privs", install(&allow), EACCES)?;
        refused("a user's invalid filter without no_new_privs", install(&bad), EACCES)?;
        refused("a user's empty filter", install(&[]), EINVAL)?;
        refused("a user's null program", seccomp(SET_MODE_FILTER, 0, 0), EFAULT)?;
        want(mode() == 0, "a refused filter was installed")?;
        let set = with_thread(set_nnp, || {})?;
        ok("PR_SET_NO_NEW_PRIVS in a second thread", set)?;
        refused("a filter under another thread's no_new_privs", install(&allow), EACCES)?;
        ok("PR_SET_NO_NEW_PRIVS", set_nnp())?;
        refused("an invalid filter under no_new_privs", install(&bad), EINVAL)?;
        ok("a user's filter under no_new_privs", install(&allow)).map(|_| ())
    })?;
    as_account(None, || {
        ok("root's filter without no_new_privs", install(&allow))?;
        want(mode() == 2, format!("PR_GET_SECCOMP gave {} after root's filter", mode()))
    })
}

/// Programs the kernel refuses, the bound on a thread's filters, and the
/// documented errors of the stubs. A refused call leaves the
/// thread's filters as they were.
pub(super) fn refusals() -> CaseResult {
    let end = insn(RET, ALLOW);
    let both = |code: u16, k: u32| vec![insn(code, k), end];
    as_account(Some(A), || {
        ok("PR_SET_NO_NEW_PRIVS", set_nnp())?;
        for (what, program) in [
            ("no return at the end", vec![end, insn(LD, 0)]),
            ("a jump past the end", both(JA, 1)),
            ("a jump backward", both(JA, u32::MAX)),
            ("a true branch past the end", vec![Insn { code: JEQ, jt: 1, jf: 0, k: 0 }, end]),
            ("a false branch past the end", vec![unless(0, 1), end]),
            ("a load past the call's data", both(LD, 64)),
            ("a load that is not aligned", both(LD, 2)),
            ("a load far out of bounds", both(LD, 0xffff_f000)),
            ("a store past the scratch memory", both(0x02, 16)),
            ("a load past the scratch memory", both(0x60, 16)),
            ("a division by 0", both(0x34, 0)),
            ("a shift by 32", both(0x64, 32)),
            ("an unknown instruction", both(0x94, 1)),
            ("a load of a half word", both(0x28, 0)),
            ("4097 instructions", vec![end; 4097]),
        ] {
            refused(what, install(&program), EINVAL)?;
        }
        let wild = Program { len: 1, insns: 8 as *const Insn };
        refused("instructions at an unmapped address", seccomp(SET_MODE_FILTER, 0, &wild as *const Program as u64), EFAULT)?;
        let kernel = Program { len: 1, insns: 0xffff_ffff_ffff_f000 as *const Insn };
        refused("instructions at a kernel address", seccomp(SET_MODE_FILTER, 0, &kernel as *const Program as u64), EFAULT)?;

        for action in [TRAP, USER_NOTIF, LOG, ERRNO | 1] {
            refused(&format!("GET_ACTION_AVAIL of {action:#x}"), available(action), EOPNOTSUPP)?;
        }
        refused("GET_ACTION_AVAIL of a null pointer", seccomp(GET_ACTION_AVAIL, 0, 0), EFAULT)?;
        refused("GET_ACTION_AVAIL with a flag", seccomp(GET_ACTION_AVAIL, 1, &ALLOW as *const u32 as u64), EINVAL)?;
        refused("SET_MODE_STRICT", seccomp(SET_MODE_STRICT, 0, 0), EINVAL)?;
        refused("PR_SET_SECCOMP of strict mode", prctl(PR_SET_SECCOMP, 1, 0), EINVAL)?;
        let mut sizes = [0u16; 3];
        refused("GET_NOTIF_SIZES", seccomp(GET_NOTIF_SIZES, 0, sizes.as_mut_ptr() as u64), EINVAL)?;
        refused("an unknown operation", seccomp(4, 0, 0), EINVAL)?;
        for flag in STUB_FLAGS {
            refused(&format!("filter flag {flag}"), install_with(flag, &[end]), EINVAL)?;
        }
        want(mode() == 0, "a refused request installed a filter")?;

        // MAX_INSNS_PER_PATH: 7 of the longest programs fit in 32768.
        let longest = vec![end; 4096];
        for n in 1..=7 {
            ok(&format!("filter {n} of 4096 instructions"), install(&longest))?;
        }
        refused("filter 8 of 4096 instructions", install(&longest), ENOMEM)?;
        reports(&read_text("/proc/self/status")?, "2", "7")
    })
}
