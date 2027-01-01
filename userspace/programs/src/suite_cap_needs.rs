//! Capability cases for the users suite (K50, `docs/users/capabilities.md`):
//! no_new_privs across fork, clone, spawn, and exec, and the capability sets
//! through capget(2), capset(2), prctl(2), exec, and `/proc/<pid>/status`. Request numbers are the rust-lang libc crate's; the
//! versions and structures are capget(2)'s.
use super::suite_sched_needs::{cat_after_exec, in_child, read_text, run_after_exec};
use super::{
    as_account, become_account, chown, exec, gettid, helper_copy, helper_report, ids, ok, pid, read_all, refused, report_is, sc,
    setresuid, setuid, wait, want, with_thread, Checked, Dir, A, EPERM, ESRCH, KEEP, SIGKILL, UA, UB, UG,
};
use breenix_suite::suite::{CaseError, CaseResult};
use libbreenix::io;
use libbreenix::process::{
    self, ForkResult, PR_CAPBSET_DROP, PR_CAPBSET_READ, PR_CAP_AMBIENT, PR_GET_KEEPCAPS, PR_GET_NO_NEW_PRIVS,
    PR_GET_SECUREBITS, PR_SET_KEEPCAPS, PR_SET_NO_NEW_PRIVS, PR_SET_SECUREBITS,
};
use libbreenix::syscall::nr;
use std::collections::HashMap;

const EFAULT: i64 = 14;
const EINVAL: i64 = 22;
/// _LINUX_CAPABILITY_VERSION_1 and _3 (capget(2)).
const V1: u32 = 0x1998_0330;
const V3: u32 = 0x2008_0522;
/// CAP_CHOWN and CAP_SYS_ADMIN.
const CHOWN: u64 = 0;
const SYS_ADMIN: u64 = 21;
/// CAP_SYSLOG in the second word, and syslog(2)'s SYSLOG_ACTION_SIZE_UNREAD.
const SYSLOG_HIGH: u32 = 1 << (34 - 32);
const SIZE_UNREAD: u64 = 9;
/// The last capability.
const LAST_CAP: u64 = 40;
/// The two data words of a full set.
const FULL: [u32; 2] = [u32::MAX, 0x1ff];
/// PR_CAP_AMBIENT's operations (libc crate).
const IS_SET: u64 = 1;
const RAISE: u64 = 2;
const LOWER: u64 = 3;
const CLEAR_ALL: u64 = 4;

fn prctl(option: i32, a: [u64; 4]) -> i64 { sc(nr::PRCTL, &[option as u64, a[0], a[1], a[2], a[3]]) }
fn set_nnp() -> i64 { prctl(PR_SET_NO_NEW_PRIVS, [1, 0, 0, 0]) }
fn nnp() -> i64 { prctl(PR_GET_NO_NEW_PRIVS, [0; 4]) }

/// The effective, permitted, and inheritable words of a capget(2) call.
type Data = [[u32; 3]; 2];
const UNTOUCHED: Data = [[0xaaaa_aaaa; 3]; 2];
const NONE: Data = [[0; 3]; 2];
const ROOT: Data = [[FULL[0], FULL[0], 0], [FULL[1], FULL[1], 0]];
/// A process that may take user ID 0 back: permitted, and not effective.
const TOGGLED: Data = [[0, FULL[0], 0], [0, FULL[1], 0]];

/// capget with this version and PID: its return, the version it left, and
/// the data.
fn capget(version: u32, pid: i32) -> (i64, u32, Data) {
    let mut header = [version, pid as u32];
    let mut data = UNTOUCHED;
    let r = sc(nr::CAPGET, &[header.as_mut_ptr() as u64, data.as_mut_ptr() as u64]);
    (r, header[0], data)
}

fn capset(version: u32, pid: i32, data: Data) -> i64 {
    let mut header = [version, pid as u32];
    sc(nr::CAPSET, &[header.as_mut_ptr() as u64, data.as_ptr() as u64])
}

/// `key`'s value in a `/proc/<pid>/status` text.
fn status_field<'a>(status: &'a str, key: &str) -> Option<&'a str> {
    status.lines().find_map(|line| line.strip_prefix(key)?.strip_prefix(':')).map(str::trim)
}

fn shows(status: &str, key: &str, expected: &str) -> Checked {
    let got = status_field(status, key);
    want(got == Some(expected), format!("status shows {key} as {got:?}, expected {expected}"))
}

/// no_new_privs: its arguments, that it cannot be cleared, that it is one
/// thread's own, and that fork, spawn, a new thread, and exec carry it.
pub(super) fn no_new_privs() -> CaseResult {
    as_account(None, || {
        want(nnp() == 0, format!("PR_GET_NO_NEW_PRIVS gave {} before it was set", nnp()))?;
        shows(&read_text("/proc/self/status")?, "NoNewPrivs", "0")?;
        for args in [[0, 0, 0, 0], [2, 0, 0, 0], [1, 1, 0, 0], [1, 0, 0, 1]] {
            refused(&format!("PR_SET_NO_NEW_PRIVS{args:?}"), prctl(PR_SET_NO_NEW_PRIVS, args), EINVAL)?;
        }
        refused("PR_GET_NO_NEW_PRIVS with an argument", prctl(PR_GET_NO_NEW_PRIVS, [1, 0, 0, 0]), EINVAL)?;
        want(nnp() == 0, "a refused PR_SET_NO_NEW_PRIVS set the attribute")?;

        // One thread's own: another thread neither gains it nor, by changing
        // the process's IDs, clears it.
        // A thread started by one that holds it holds it too.
        let (set, inherited) =
            with_thread(|| (set_nnp(), std::thread::spawn(nnp).join().unwrap_or(-1)), || {})?;
        ok("PR_SET_NO_NEW_PRIVS in a second thread", set)?;
        want(inherited == 1, format!("a thread started under no_new_privs reads {inherited}"))?;
        want(nnp() == 0, "a second thread's no_new_privs reached the first")?;
        sibling_change_keeps_it()?;

        ok("PR_SET_NO_NEW_PRIVS", set_nnp())?;
        ok("PR_SET_NO_NEW_PRIVS again", set_nnp())?;
        refused("clearing no_new_privs", prctl(PR_SET_NO_NEW_PRIVS, [0; 4]), EINVAL)?;
        want(nnp() == 1, format!("PR_GET_NO_NEW_PRIVS gave {} once set", nnp()))?;
        shows(&read_text("/proc/self/status")?, "NoNewPrivs", "1")?;
        in_child("no_new_privs after fork and a change of user", || {
            if nnp() != 1 { return 1; }
            if become_account(A).is_err() { return 2; }
            if nnp() != 1 { return 3; }
            0
        })?;
        shows(&cat_after_exec("/proc/self/status")?, "NoNewPrivs", "1")?;
        let argv = [b"sleep\0".as_ptr(), b"10\0".as_ptr(), core::ptr::null()];
        let spawned = process::spawnv(b"/bin/sleep\0", argv.as_ptr()).map_err(|e| format!("spawn /bin/sleep: {e}"))?.raw() as i32;
        let shown = read_text(&format!("/proc/{spawned}/status"));
        sc(nr::KILL, &[spawned as u64, SIGKILL as u64]);
        wait(spawned)?;
        shows(&shown?, "NoNewPrivs", "1")
    })
}

/// In a child: a second thread sets no_new_privs and waits while the first
/// changes the process's user IDs, which reach each thread; the second
/// thread must hold the new IDs and its own no_new_privs still.
fn sibling_change_keeps_it() -> Checked {
    in_child("no_new_privs of a thread whose sibling changed the user IDs", || {
        let (set_tx, set_rx) = std::sync::mpsc::channel();
        let (changed_tx, changed_rx) = std::sync::mpsc::channel::<()>();
        let peer = std::thread::spawn(move || {
            let _ = set_tx.send(set_nnp());
            let _ = changed_rx.recv();
            (nnp(), super::resuid())
        });
        if set_rx.recv() != Ok(0) { return 1; }
        if setresuid(UA, UA, UA) != 0 { return 2; }
        let _ = changed_tx.send(());
        let Ok((held, uids)) = peer.join() else { return 3 };
        if uids != [UA; 3] { return 4; }
        if held != 1 { return 5; }
        if nnp() != 0 { return 6; }
        0
    })
}

/// The `ids` report of `program` run by a second thread, which sets
/// no_new_privs first if `attribute`, in a process whose first thread has
/// not: exec from a thread that does not lead its process.
fn thread_exec(program: &str, attribute: bool) -> Result<HashMap<String, String>, CaseError> {
    let (r, w) = io::pipe()?;
    match process::fork()? {
        ForkResult::Child => {
            let _ = io::close(r);
            if become_account(A).is_err() { process::exit(2) }
            let program = program.to_string();
            let fd = w.raw() as i64;
            let _ = std::thread::spawn(move || {
                if !attribute || set_nnp() == 0 { exec(&program, &["p", "ids", "FD"], Some(fd)); }
                process::exit(3)
            })
            .join();
            process::exit(4)
        }
        ForkResult::Parent(child) => {
            let _ = io::close(w);
            let out = read_all(r);
            let _ = io::close(r);
            let status = wait(child.raw() as i32)?;
            want(status == 0, format!("a thread's exec ended with status {status:#x}"))?;
            Ok(String::from_utf8_lossy(&out).lines()
                .filter_map(|line| line.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
                .collect())
        }
    }
}

/// Set-ID programs under no_new_privs run with the caller's own identity,
/// whichever way the attribute reached the exec; without it, the same
/// program gains its owner's.
pub(super) fn nnp_set_id() -> CaseResult {
    let dir = Dir::new("nnp", 0o755, 0, 0)?;
    let other = helper_copy(&dir, "p", UB, UG, 0o6755)?;
    let root = helper_copy(&dir, "r", 0, 0, 0o6755)?;
    let args = &["p", "ids", "FD"];
    let (report, _) = helper_report(&other, args, || become_account(A))?;
    report_is(&report, "resuid", &ids([UA, UB, UB]), "a set-ID program without no_new_privs")?;
    report_is(&report, "nnp", "0", "a set-ID program without no_new_privs")?;

    let plain = |report: &HashMap<String, String>, what: &str| -> Checked {
        report_is(report, "resuid", &ids([UA; 3]), what)?;
        report_is(report, "resgid", &ids([UA; 3]), what)?;
        report_is(report, "secure", "0", what)?;
        report_is(report, "nnp", "1", what)
    };
    for (program, owner, uid) in [(&other, "another user", UB), (&root, "root", 0)] {
        let what = format!("a set-ID program of {owner} run by a thread without no_new_privs");
        let report = thread_exec(program, false)?;
        report_is(&report, "resuid", &ids([UA, uid, uid]), &what)?;
        report_is(&report, "nnp", "0", &what)?;
        let (report, _) = helper_report(program, args, || {
            become_account(A)?;
            ok("PR_SET_NO_NEW_PRIVS", set_nnp()).map(|_| ())
        })?;
        plain(&report, &format!("a set-ID program of {owner} under no_new_privs"))?;
        plain(&thread_exec(program, true)?, &format!("a set-ID program of {owner} run by a thread under no_new_privs"))?;
    }
    // Set by root here, then carried through fork and the change of user.
    ok("PR_SET_NO_NEW_PRIVS", set_nnp())?;
    let (report, _) = helper_report(&root, args, || become_account(A))?;
    plain(&report, "a set-ID program of root whose parent set no_new_privs").map_err(CaseError::from)
}

/// The Cap lines of a status text, for these effective and permitted sets.
fn cap_lines(status: &str, effective: &str, permitted: &str) -> Checked {
    shows(status, "CapInh", "0000000000000000")?;
    shows(status, "CapPrm", permitted)?;
    shows(status, "CapEff", effective)?;
    shows(status, "CapBnd", "000001ffffffffff")?;
    shows(status, "CapAmb", "0000000000000000")
}

/// capget(2) reports the sets the user IDs give, in each version's layout,
/// and agrees with /proc/<pid>/status.
pub(super) fn capget_sets() -> CaseResult {
    const NO: &str = "0000000000000000";
    const YES: &str = "000001ffffffffff";
    let expect = |what: &str, got: (i64, u32, Data), wanted: (i64, u32, Data)| {
        want(got == wanted, format!("{what}: capget gave {got:x?}, expected {wanted:x?}"))
    };
    as_account(None, || {
        expect("root", capget(V3, 0), (0, V3, ROOT))?;
        expect("root by its process ID", capget(V3, pid()), (0, V3, ROOT))?;
        expect("root by its thread ID", capget(V3, gettid() as i32), (0, V3, ROOT))?;
        expect("version 1", capget(V1, 0), (0, V1, [ROOT[0], UNTOUCHED[1]]))?;
        expect("an unknown version", capget(5, 0), (-EINVAL, V3, UNTOUCHED))?;
        expect("PID -1", capget(V3, -1), (-EINVAL, V3, UNTOUCHED))?;
        expect("a PID with no process", capget(V3, i32::MAX), (-ESRCH, V3, UNTOUCHED))?;
        let mut header = [0u32, 0];
        ok("asking for the preferred version", sc(nr::CAPGET, &[header.as_mut_ptr() as u64, 0]))?;
        want(header[0] == V3, format!("the preferred version reads {:#x}", header[0]))?;
        refused("a null header", sc(nr::CAPGET, &[0, 0]), EFAULT)?;
        cap_lines(&read_text("/proc/self/status")?, YES, YES)?;
        let last = read_text("/proc/sys/kernel/cap_last_cap")?;
        want(last == format!("{LAST_CAP}\n"), format!("cap_last_cap reads {last:?}"))?;
        // Saved user ID 0: privilege it does not use and may take back.
        ok("setresuid", setresuid(KEEP, UA, 0))?;
        expect("effective user ID ua, saved 0", capget(V3, 0), (0, V3, TOGGLED))?;
        cap_lines(&read_text("/proc/self/status")?, NO, YES)?;
        ok("setuid back to 0", setresuid(KEEP, 0, KEEP))?;
        expect("effective user ID 0 again", capget(V3, 0), (0, V3, ROOT))
    })?;
    as_account(Some(A), || {
        expect("a user", capget(V3, 0), (0, V3, NONE))?;
        expect("a user asking about init", capget(V3, 1), (0, V3, ROOT))?;
        cap_lines(&read_text("/proc/self/status")?, NO, NO)
    })
}

/// Requests that capabilities(7) refuses, to root and to a user. None of them
/// changes a set.
pub(super) fn cap_refusals() -> CaseResult {
    as_account(None, || {
        ok("capset of root's own sets", capset(V3, 0, ROOT))?;
        ok("capset by thread ID", capset(V3, gettid() as i32, ROOT))?;
        ok("capset by process ID", capset(V3, pid(), ROOT))?;
        refused("effective without permitted", capset(V3, 0, [[1, 0, 0], [0; 3]]), EPERM)?;
        refused("capset on init", capset(V3, 1, ROOT), EPERM)?;
        refused("an unknown version", capset(5, 0, ROOT), EINVAL)?;
        let mut header = [V3, 0];
        refused("capset with null data", sc(nr::CAPSET, &[header.as_mut_ptr() as u64, 0]), EFAULT)?;

        for cap in [0, LAST_CAP] {
            want(prctl(PR_CAPBSET_READ, [cap, 0, 0, 0]) == 1, format!("capability {cap} is not in the bounding set"))?;
            want(prctl(PR_CAP_AMBIENT, [IS_SET, cap, 0, 0]) == 0, format!("capability {cap} is in the ambient set"))?;
        }
        refused("PR_CAPBSET_READ past the last", prctl(PR_CAPBSET_READ, [LAST_CAP + 1, 0, 0, 0]), EINVAL)?;
        refused("root's PR_CAPBSET_DROP past the last", prctl(PR_CAPBSET_DROP, [LAST_CAP + 1, 0, 0, 0]), EINVAL)?;
        refused("PR_CAP_AMBIENT_IS_SET past the last", prctl(PR_CAP_AMBIENT, [IS_SET, LAST_CAP + 1, 0, 0]), EINVAL)?;
        refused("raising what is not inheritable", prctl(PR_CAP_AMBIENT, [RAISE, CHOWN, 0, 0]), EPERM)?;
        refused("securebits past the last", prctl(PR_SET_SECUREBITS, [1 << 8, 0, 0, 0]), EINVAL)?;
        want(prctl(PR_GET_SECUREBITS, [0; 4]) == 0, "a refused PR_SET_SECUREBITS set a bit")?;
        want(capget(V3, 0) == (0, V3, ROOT), "a refused request changed root's sets")
    })?;
    as_account(Some(A), || {
        ok("capset of a user's own empty sets", capset(V3, 0, NONE))?;
        refused("a user's capset of root's sets", capset(V3, 0, ROOT), EPERM)?;
        refused("a user's inheritable capability", capset(V3, 0, [[0, 0, 1], [0; 3]]), EPERM)?;
        refused("a user's PR_CAPBSET_DROP", prctl(PR_CAPBSET_DROP, [SYS_ADMIN, 0, 0, 0]), EPERM)?;
        refused("a user's PR_SET_SECUREBITS", prctl(PR_SET_SECUREBITS, [0; 4]), EPERM)?;
        want(capget(V3, 0) == (0, V3, NONE), "a refused request changed a user's sets")?;
        refused("setuid(0) after a refused capset", setuid(0), EPERM)
    })
}

/// The first data word of these sets, with the second one empty.
fn low(effective: u32, permitted: u32, inheritable: u32) -> Data {
    [[effective, permitted, inheritable], [0; 3]]
}

/// A capability that root gives up is one that the kernel's checks miss, a permitted
/// one can be made effective again, and one that left the permitted set
/// is gone until an exec, which the bounding set limits.
pub(super) fn cap_changes() -> CaseResult {
    let dir = Dir::new("caps", 0o755, 0, 0)?;
    let file = dir.file("f", 0, 0, 0o644, b"x")?;
    as_account(None, || {
        ok("chown with CAP_CHOWN", chown(&file, UA, UA))?;
        ok("making CAP_CHOWN ineffective", capset(V3, 0, [[FULL[0] & !(1 << CHOWN), FULL[0], 0], ROOT[1]]))?;
        refused("root's chown without CAP_CHOWN", chown(&file, UB, UB), EPERM)?;
        ok("making it effective again", capset(V3, 0, ROOT))?;
        ok("chown with CAP_CHOWN again", chown(&file, UB, UB))?;

        ok("PR_CAPBSET_DROP", prctl(PR_CAPBSET_DROP, [CHOWN, 0, 0, 0]))?;
        want(prctl(PR_CAPBSET_READ, [CHOWN, 0, 0, 0]) == 0, "the dropped capability is still in the bounding set")?;
        ok("chown after the drop, which leaves the other sets", chown(&file, UA, UA))?;
        let after = cat_after_exec("/proc/self/status")?;
        for key in ["CapPrm", "CapEff", "CapBnd"] { shows(&after, key, "000001fffffffffe")?; }

        // The kernel's log is CAP_SYSLOG's alone.
        for (what, words, may) in [("CAP_SYS_ADMIN", [1 << SYS_ADMIN, 0], false), ("CAP_SYSLOG", [0, SYSLOG_HIGH], true)] {
            ok("one effective capability", capset(V3, 0, [[words[0], FULL[0], 0], [words[1], FULL[1], 0]]))?;
            let unread = sc(nr::SYSLOG, &[SIZE_UNREAD, 0, 0]);
            want(if may { unread >= 0 } else { unread == -EPERM }, format!("the size of the log with {what} alone gave {unread}"))?;
        }

        ok("giving up each capability", capset(V3, 0, NONE))?;
        refused("root's chown without a capability", chown(&file, UB, UB), EPERM)?;
        refused("taking one back", capset(V3, 0, low(2, 2, 0)), EPERM)?;
        refused("PR_CAPBSET_DROP without CAP_SETPCAP", prctl(PR_CAPBSET_DROP, [SYS_ADMIN, 0, 0, 0]), EPERM)?;
        refused("setgroups without CAP_SETGID", super::setgroups(&[UB]), EPERM)
    })
}

/// A cat whose file has CAP_NET_BIND_SERVICE and CAP_NET_ADMIN, run by a user. The kernel
/// reads them after each change, and a write of a byte or a chown, by root too, ends them.
pub(super) fn cap_file() -> CaseResult {
    const NAME: &core::ffi::CStr = c"security.capability";
    const ENODATA: i64 = 61;
    let dir = Dir::new("cap-file", 0o755, 0, 0)?;
    let program = dir.path("cat");
    std::fs::copy("/bin/cat", &program).map_err(|e| CaseError::from(format!("{program}: {e}")))?;
    ok("chmod", super::chmod(&program, 0o755))?;
    let path = std::ffi::CString::new(program.as_str()).map_err(|e| CaseError::from(e.to_string()))?;
    let set = |effective: u8| {
        let value: [u8; 20] = core::array::from_fn(|at| match at { 0 => effective, 3 => 2, 5 => 0x14, _ => 0 });
        sc(nr::SETXATTR, &[path.as_ptr() as u64, NAME.as_ptr() as u64, value.as_ptr() as u64, 20, 0])
    };
    let length = || sc(nr::GETXATTR, &[path.as_ptr() as u64, NAME.as_ptr() as u64, 0, 0]);
    let runs = |permitted: &str, effective: &str| as_account(Some(A), || {
        let status = run_after_exec(&program, "/proc/self/status")?;
        shows(&status, "CapPrm", permitted)?;
        shows(&status, "CapEff", effective)
    });
    const NO: &str = "0000000000000000";
    const NET: &str = "0000000000001400";
    runs(NO, NO)?;
    ok("setting the capabilities", set(1))?;
    want(length() == 20, format!("they read as {} bytes", length()))?;
    runs(NET, NET)?;
    ok("without the effective bit", set(0))?;
    runs(NET, NO)?;
    as_account(Some(A), || refused("a user's setxattr", set(1), EPERM))?;
    let file = std::fs::OpenOptions::new().write(true).open(&program).map_err(|e| CaseError::from(e.to_string()))?;
    std::os::unix::fs::FileExt::write_at(&file, b"\x7f", 0).map_err(|e| CaseError::from(e.to_string()))?;
    drop(file);
    refused("the capabilities after a write", length(), ENODATA)?;
    runs(NO, NO)?;
    ok("setting them again", set(1))?;
    runs(NET, NET)?;
    ok("chown to the same user", chown(&program, 0, 0))?;
    refused("the capabilities after a chown", length(), ENODATA)?;
    runs(NO, NO)
}

/// A user keeps a capability over the change of user ID with
/// PR_SET_KEEPCAPS and over an exec with the ambient set, has that one and no other,
/// and loses it with the ambient set or in a set-ID exec.
pub(super) fn cap_ambient() -> CaseResult {
    const NO: &str = "0000000000000000";
    const ONE: &str = "0000000000000001";
    let dir = Dir::new("ambient", 0o755, 0, 0)?;
    let file = dir.file("f", 0, 0, 0o644, b"x")?;
    let set_id = dir.path("cat");
    std::fs::copy("/bin/cat", &set_id).map_err(|e| CaseError::from(format!("{set_id}: {e}")))?;
    as_account(None, || {
        ok("chown of the set-ID program", chown(&set_id, UB, UB))?;
        ok("its set-user-ID bit", super::chmod(&set_id, 0o4755))?;
        want(prctl(PR_GET_KEEPCAPS, [0; 4]) == 0, "keep-capabilities was set")?;
        refused("PR_SET_KEEPCAPS 2", prctl(PR_SET_KEEPCAPS, [2, 0, 0, 0]), EINVAL)?;
        ok("PR_SET_KEEPCAPS", prctl(PR_SET_KEEPCAPS, [1, 0, 0, 0]))?;
        ok("setresuid", setresuid(UA, UA, UA))?;
        want(capget(V3, 0) == (0, V3, TOGGLED), "the kept sets are not permitted ones alone")?;
        refused("chown with a permitted capability alone", chown(&file, UA, UA), EPERM)?;
        ok("one capability of the kept ones", capset(V3, 0, low(1, 1, 1)))?;
        ok("a user's chown with CAP_CHOWN", chown(&file, UA, UA))?;
        refused("setuid(0) without CAP_SETUID", setuid(0), EPERM)?;

        let lines = |status: &str, one: &str, ambient: &str| -> Checked {
            shows(status, "CapInh", ONE)?;
            shows(status, "CapPrm", one)?;
            shows(status, "CapEff", one)?;
            shows(status, "CapAmb", ambient)
        };
        lines(&cat_after_exec("/proc/self/status")?, NO, NO)?;
        ok("PR_CAP_AMBIENT_RAISE", prctl(PR_CAP_AMBIENT, [RAISE, CHOWN, 0, 0]))?;
        refused("raising what is not permitted", prctl(PR_CAP_AMBIENT, [RAISE, SYS_ADMIN, 0, 0]), EPERM)?;
        want(prctl(PR_CAP_AMBIENT, [IS_SET, CHOWN, 0, 0]) == 1, "the raised capability is not in the ambient set")?;
        lines(&cat_after_exec("/proc/self/status")?, ONE, ONE)?;
        lines(&run_after_exec(&set_id, "/proc/self/status")?, NO, NO)?;
        ok("PR_CAP_AMBIENT_LOWER", prctl(PR_CAP_AMBIENT, [LOWER, CHOWN, 0, 0]))?;
        lines(&cat_after_exec("/proc/self/status")?, NO, NO)?;
        ok("PR_CAP_AMBIENT_RAISE again", prctl(PR_CAP_AMBIENT, [RAISE, CHOWN, 0, 0]))?;
        ok("PR_CAP_AMBIENT_CLEAR_ALL", prctl(PR_CAP_AMBIENT, [CLEAR_ALL, 0, 0, 0]))?;
        want(prctl(PR_CAP_AMBIENT, [IS_SET, CHOWN, 0, 0]) == 0, "PR_CAP_AMBIENT_CLEAR_ALL left a capability")
    })
}
