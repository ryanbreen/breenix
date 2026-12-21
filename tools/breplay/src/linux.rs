//! Linux only. Use the same session, caps, and PTY driver as bcapture.
use crate::terminal;
use bu_case::Case;
use bu_sys::Resource;
pub use bu_sys::{kill_process_group, nonblocking};
use std::{
    ffi::CStr,
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    path::Path,
    process::Command,
};

#[test]
fn full_account_still_runs_a_command() {
    // These 24 threads exceed a hard limit of 20, so this child cannot fork,
    // and exec(2) still works. A full container fails the fork the same way
    // for an account with room, so the case must not keep that 20.
    // getrlimit(2) exempts root and two capabilities, so check that the fork
    // fails with EAGAIN before trusting the result.
    let (_open, closed) = std::sync::mpsc::channel::<()>();
    let closed = std::sync::Arc::new(std::sync::Mutex::new(closed));
    for _ in 0..24 {
        let closed = closed.clone();
        std::thread::spawn(move || closed.lock().unwrap().recv());
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.arg("--list").stdout(std::process::Stdio::null());
    unsafe extern "C" {
        fn getrlimit(which: i32, pair: *mut [u64; 2]) -> i32;
        fn setrlimit(which: i32, pair: *const [u64; 2]) -> i32;
        fn fork() -> i32;
        fn _exit(status: i32) -> !;
    }
    // SAFETY: only system calls on live stack storage between fork and exec.
    unsafe {
        command.pre_exec(|| {
            if setrlimit(6, &[20, 20]) < 0 {
                return Err(io::Error::last_os_error());
            }
            match fork() {
                0 => _exit(0),
                // EPERM: the limit exempts this account.
                pid if pid > 0 => return Err(io::Error::from_raw_os_error(1)),
                _ => {
                    let error = io::Error::last_os_error();
                    if error.raw_os_error() != Some(11) {
                        return Err(error);
                    }
                }
            }
            limit_processes()?;
            let mut limits = [0; 2];
            if getrlimit(6, &mut limits) < 0 {
                return Err(io::Error::last_os_error());
            }
            if limits != [14, 14] {
                // ERANGE: the case may start more than its 14 processes.
                return Err(io::Error::from_raw_os_error(34));
            }
            Ok(())
        });
    }
    assert!(command.status().unwrap().success());
}

#[test]
fn unencodable_character_errno() {
    // POSIX wcrtomb(3) sets EILSEQ for an unrepresentable character.
    unsafe extern "C" {
        fn wcrtomb(out: *mut u8, wc: i32, state: *mut std::ffi::c_void) -> usize;
    }
    let mut buf = [0; 64];
    // SAFETY: the C locale needs one byte, and this is the sole caller
    // using the implicit conversion state. A surrogate cannot be encoded.
    let n = unsafe { wcrtomb(buf.as_mut_ptr(), 0xd800, std::ptr::null_mut()) };
    let error = io::Error::last_os_error();
    assert_eq!(n, usize::MAX);
    assert!(invalid_name(&error), "{error:?}");
}

pub fn invalid_name(error: &io::Error) -> bool {
    // wcrtomb(3), unencodable_character_errno: 0xd800 on ARM64 Linux
    // in the pinned bcapture image returned errno 84 (uncategorized by std).
    const EILSEQ: i32 = 84;
    error.raw_os_error() == Some(EILSEQ)
}

pub fn priority() -> io::Result<(i32, i32)> {
    // Linux getpriority(2), priority_from_the_launcher.
    Ok((
        bu_sys::process::getpriority(bu_sys::process::Scope::Process, 0)?,
        19,
    ))
}

/// As process 1 the runner has a PID namespace of its own (pid_namespaces(7)),
/// so the suite's processes are the whole account.
pub fn private_account() -> io::Result<bool> {
    Ok(std::process::id() == 1)
}

/// chroot(2) needs CAP_SYS_CHROOT. Accept root only where the bounding set
/// keeps the process from gaining more than the suite needs.
pub fn contained_root() -> io::Result<bool> {
    let ids = bu_sys::user_ids();
    if ids == (0, 0) {
        // proc_pid_status(5), CapBnd. The pinned image, run with just SETGID,
        // SETUID, and SYS_CHROOT, read 00000000000400c0.
        const NEEDED: u64 = 0x400c0;
        let bound = std::fs::read_to_string("/proc/self/status")?
            .lines()
            .find_map(|l| u64::from_str_radix(l.strip_prefix("CapBnd:")?.trim(), 16).ok());
        if bound == Some(NEEDED) {
            return Ok(true);
        }
    }
    if ids.0 == 0 || ids.0 != ids.1 {
        return Err(io::Error::other("requires an unprivileged account"));
    }
    Ok(false)
}

pub fn pair() -> io::Result<(File, File)> {
    let (master, slave) = bu_sys::process::terminal_pair()?;
    let mut attrs = bu_sys::terminal_attributes(slave.as_fd())
        .map_err(|_| io::Error::other("read terminal attributes"))?;
    bu_sys::terminal::cfmakeraw(&mut attrs);
    bu_sys::set_terminal_attributes(slave.as_fd(), bu_sys::terminal::TCSANOW, &attrs)
        .map_err(|_| io::Error::other("raw terminal"))?;
    Ok((master, slave))
}

// Linux arm64 and x86-64 syscall ABI. landlock_create_ruleset(2),
// landlock_add_rule(2), landlock_restrict_self(2), and PR_SET_NO_NEW_PRIVS(2).
unsafe extern "C" {
    fn open(path: *const std::ffi::c_char, flags: i32, ...) -> i32;
    fn syscall(n: i64, ...) -> i64;
    fn prctl(option: i32, ...) -> i32;
}
const CREATE: i64 = 444;
const ADD: i64 = 445;
const RESTRICT: i64 = 446;
const NO_NEW_PRIVS: i32 = 38;
const PATH_BENEATH: u32 = 1;
// landlock(7), ABI 3: EXECUTE through TRUNCATE, including REFER.
const ALL: u64 = (1 << 15) - 1;
const EXECUTE: u64 = 1;
const WRITE_FILE: u64 = 1 << 1;
const READ_FILE: u64 = 1 << 2;
const READ_DIR: u64 = 1 << 3;

/// Name a file for a Landlock rule without opening it for I/O.
fn path_only(path: &CStr) -> io::Result<OwnedFd> {
    // Linux open(2) O_PATH on arm64 and x86-64, checked by
    // path_only_refuses_reads. Std's custom_flags cannot pass it: on
    // aarch64 musl std masked it out with the access mode bits, and the
    // descriptor read /dev/null.
    const O_PATH: u32 = 0x200000;
    bu_sys::shell::open(path, O_PATH)
}

#[test]
fn path_only_refuses_reads() {
    use std::io::Read;
    // open(2): read(2) on an O_PATH descriptor fails with EBADF, where a
    // read-only open of /dev/null reads end of file.
    const EBADF: i32 = 9;
    let mut byte = [0];
    assert_eq!(File::open("/dev/null").unwrap().read(&mut byte).unwrap(), 0);
    let error = File::from(path_only(c"/dev/null").unwrap())
        .read(&mut byte)
        .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(EBADF), "{error:?}");
}

fn allow(rules: &OwnedFd, path: &Path, access: u64) -> io::Result<()> {
    let file = File::open(path)
        .map_err(|e| io::Error::other(format!("open Landlock path {path:?}: {e}")))?;
    allow_fd(rules, path, file.as_raw_fd(), access)
}

fn allow_fd(rules: &OwnedFd, path: &Path, parent_fd: i32, access: u64) -> io::Result<()> {
    add_rule(rules, parent_fd, access)
        .map_err(|e| io::Error::other(format!("Landlock rule {path:?}: {e}")))
}

fn add_rule(rules: &OwnedFd, parent_fd: i32, access: u64) -> io::Result<()> {
    // landlock_add_rule(2), struct landlock_path_beneath_attr.
    #[repr(C, packed)]
    struct Beneath {
        allowed_access: u64,
        parent_fd: i32,
    }
    let attr = Beneath {
        allowed_access: access,
        parent_fd,
    };
    // SAFETY: Both descriptors and the packed record live through the call.
    if unsafe { syscall(ADD, rules.as_raw_fd(), PATH_BENEATH, &attr, 0u32) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Let a case add 14 processes to those its account already runs. With the
/// runner and the case itself, that is 16 on an account of its own.
///
/// getrlimit(2) says that RLIMIT_NPROC counts the threads of the real user ID,
/// and that fork(2) fails with EAGAIN once they reach the limit. The count
/// covers the host, so a fixed 16 left no room where other containers ran 28
/// threads under the same ID (#4130). The container's /proc omits them, so
/// find the lowest limit that still permits a fork. Real user ID 0 is
/// exempt and gets the bare 14.
///
/// If the hard limit refuses a fork too, the count is unknown: the account may
/// have no room left, or other accounts may fill the container, which fails
/// with the same EAGAIN. The case then gets the bare 14, which counts the
/// account's other threads. A command that starts no child can still run.
///
/// The count is a sample. Other processes of the account that start or exit
/// later change the room by as many, and a container that fills up during the
/// search raises the count.
///
/// Call it between fork and exec. Each probe is reaped before the next, so
/// the count leaves them out.
fn limit_processes() -> io::Result<()> {
    const RLIMIT_NPROC: i32 = 6;
    const EAGAIN: i32 = 11;
    const EXTRA: u64 = 14;
    unsafe extern "C" {
        fn getrlimit(which: i32, pair: *mut [u64; 2]) -> i32;
        fn setrlimit(which: i32, pair: *const [u64; 2]) -> i32;
        fn fork() -> i32;
        fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
        fn _exit(status: i32) -> !;
    }
    let set = |pair: [u64; 2]| {
        // SAFETY: setrlimit(2) reads two live 64-bit words.
        if unsafe { setrlimit(RLIMIT_NPROC, &pair) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    let mut limits = [0; 2];
    // SAFETY: getrlimit(2) writes two 64-bit words to the exclusive array.
    if unsafe { getrlimit(RLIMIT_NPROC, &mut limits) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let [soft, hard] = limits;
    let permits = |limit| {
        set([limit, hard])?;
        // SAFETY: this process has one thread, and its child only exits.
        // waitpid(2) takes a null status for a child of this process.
        unsafe {
            let pid = fork();
            if pid == 0 {
                _exit(0);
            }
            if pid < 0 {
                let error = io::Error::last_os_error();
                return match error.raw_os_error() {
                    Some(EAGAIN) => Ok(false),
                    _ => Err(error),
                };
            }
            while waitpid(pid, std::ptr::null_mut(), 0) < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        }
        Ok(true)
    };
    // A limit of `count` refuses the fork, and `count + 1` permits it.
    let (mut count, mut free) = (0, hard.min(16));
    while !permits(free)? {
        if free == hard {
            let limit = EXTRA.min(soft);
            return set([limit, limit]);
        }
        count = free;
        free = free.saturating_mul(2).min(hard);
    }
    while free - count > 1 {
        let middle = count + (free - count) / 2;
        if permits(middle)? {
            free = middle;
        } else {
            count = middle;
        }
    }
    let limit = count.saturating_add(EXTRA).min(soft);
    set([limit, limit])
}

/// Suites whose commands report on processes and the system from proc(5).
/// Each one reads /proc and the account files, read-only. Other suites
/// keep /proc closed.
fn process_table(program: &str) -> bool {
    matches!(
        program,
        "ps" | "top"
            | "pgrep"
            | "pkill"
            | "pidwait"
            | "killall"
            | "pidof"
            | "pstree"
            | "pmap"
            | "pwdx"
            | "fuser"
            | "skill"
            | "snice"
            | "free"
            | "uptime"
            | "vmstat"
            | "w"
            | "slabtop"
            | "iostat"
            | "pidstat"
            // CPU counters, and the activity collector's samples. sa1's
            // restart records the CPU count from /proc/stat.
            | "mpstat"
            | "sadc"
            | "sa1"
            // Open files, descriptors, and locks under each process.
            | "lsof"
            | "lsfd"
            | "lslocks"
            // Socket tables under /proc/net, and their owners for -p.
            | "ss"
            // A stop selected by --user alone reads process owners from proc(5).
            | "start-stop-daemon"
    )
}

pub fn shared_domain(program: &str, case: &Case) -> bool {
    case.env.contains_key("BTEST_PROCESS")
        && matches!(
            program,
            "pgrep" | "pmap" | "pwdx" | "fuser" | "pidof" | "lsof" | "lsfd"
        )
}

fn restrict(rules: &OwnedFd) -> io::Result<()> {
    // SAFETY: the descriptor is live, and both calls take only integers.
    if unsafe { prctl(NO_NEW_PRIVS, 1usize, 0usize, 0usize, 0usize) } < 0
        || unsafe { syscall(RESTRICT, rules.as_raw_fd(), 0u32) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn command(
    binary: &Path,
    dir: &Path,
    case: &Case,
    program: &str,
    _slave: Option<&File>,
) -> io::Result<Command> {
    let mut cmd = terminal::command(binary.as_os_str(), case.script.as_ref())?;
    if cmd.get_program() != binary {
        // The job supervisor re-execs breplay. Like the command, it must
        // run from the private executable volume, outside the writable case.
        let supervisor = dir.with_file_name(".pty-job");
        if !supervisor.try_exists()? {
            crate::stage("breplay", Path::new(cmd.get_program()), &supervisor)
                .map_err(|e| io::Error::other(e.to_string()))?;
        }
        let mut staged = Command::new(supervisor);
        staged.args(cmd.get_args());
        cmd = staged;
    }
    // SAFETY: only system calls and stack storage between fork and exec.
    unsafe { cmd.pre_exec(limit_processes) };
    bu_sys::prepare_case_child(
        &mut cmd,
        &[
            (Resource::CpuSeconds, 2),
            (Resource::FileSize, 16 << 20),
            (
                Resource::AddressSpace,
                case.fuzz.as_ref().map_or(64 << 20, |f| f.memory),
            ),
        ],
    );
    // landlock_create_ruleset(2): first u64 of ruleset_attr is handled_access_fs.
    // SAFETY: pass exactly one live u64 and own the new close-on-exec fd.
    let rules = unsafe {
        let fd = syscall(CREATE, &ALL, 8usize, 0u32);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        OwnedFd::from_raw_fd(fd as i32)
    };
    allow(&rules, dir, ALL)?;
    allow(&rules, binary, READ_FILE | EXECUTE)?;
    for helper in crate::helpers(program, case) {
        allow(&rules, &binary.with_file_name(helper), READ_FILE | EXECUTE)?;
    }
    if program == "tar" && case.id == "x-unsupported" {
        allow(&rules, Path::new("/proc"), READ_DIR)?;
        allow(&rules, Path::new("/proc/version"), READ_FILE)?;
    }
    if program == "find" && case.id == "proc-status" {
        allow(&rules, Path::new("/proc"), READ_DIR)?;
    }
    if program == "lscpu" {
        // lscpu reads the system before it checks columns, as the reference does.
        allow(&rules, Path::new("/proc/cpuinfo"), READ_FILE)?;
    }
    if process_table(program) {
        // proc(5): read the container's process table without write access.
        allow(&rules, Path::new("/proc"), READ_FILE | READ_DIR)?;
    }
    // namei -o and -l name the owner and group of each component.
    if crate::identity(program) || process_table(program) || program == "namei" {
        for path in ["/etc/passwd", "/etc/group"] {
            allow(&rules, Path::new(path), READ_FILE)?;
        }
    }
    if matches!(program, "newgrp" | "sg") {
        // The group is looked up in the group file before any privilege check.
        allow(&rules, Path::new("/etc/group"), READ_FILE)?;
    }
    // The redirect names localhost, so the second host differs.
    // getent's loopback case reads the address's first host line.
    if matches!(program, "hostname" | "dnsdomainname")
        || program == "wget" && case.id == "cve-2021-31879-redirect-login"
        || program == "getent" && case.id == "loopback"
    {
        allow(&rules, Path::new("/etc/hosts"), READ_FILE)?;
    }
    if cmd.get_program() != binary {
        allow(&rules, Path::new(cmd.get_program()), READ_FILE | EXECUTE)?;
    }
    allow(&rules, Path::new("/dev"), READ_FILE | READ_DIR)?;
    if crate::recorder_shell(program, case) {
        // The pinned container has a private devpts mount, including ptmx.
        allow(&rules, Path::new("/dev/pts"), READ_FILE | WRITE_FILE)?;
    }
    if crate::shell(program, case) {
        allow(&rules, Path::new("/bin/sh"), READ_FILE | EXECUTE)?;
    }
    // open(2): O_PATH names the device without opening it. The runner
    // may have no controlling terminal when it registers /dev/tty.
    for (device, name) in [(c"/dev/null", "/dev/null"), (c"/dev/tty", "/dev/tty")] {
        let file = path_only(device)
            .map_err(|e| io::Error::other(format!("open Landlock path {name}: {e}")))?;
        allow_fd(
            &rules,
            Path::new(name),
            file.as_raw_fd(),
            READ_FILE | WRITE_FILE,
        )?;
    }
    // Native dynamic loaders need their shared libraries. Keep them read-only.
    for path in ["/lib", "/lib64", "/usr/lib"] {
        if Path::new(path).is_dir() {
            allow(&rules, Path::new(path), READ_FILE | READ_DIR | EXECUTE)?;
        }
    }
    if shared_domain(program, case) {
        // landlock(7) subjects protected proc records to ptrace checks.
        // Restrict the case thread here so both the command and the two
        // workers inherit one domain.
        restrict(&rules)?;
        return Ok(cmd);
    }
    let proc_entry = match (program, case.id.as_str()) {
        ("df", _) => Some((c"/proc/self/mounts", READ_FILE)),
        // umount reads its own mount table, proc_pid_mountinfo(5), first.
        ("umount", _) => Some((c"/proc/self/mountinfo", READ_FILE)),
        ("ls", "proc-self-fd" | "fd-color" | "fd-classify" | "fd-recursive") => {
            Some((c"/proc/self/fd", READ_DIR))
        }
        _ => None,
    };
    // SAFETY: static C string and owned fds, without allocations after fork.
    unsafe {
        cmd.pre_exec(move || {
            if let Some((path, access)) = proc_entry {
                // proc_pid_mounts(5) and proc_pid_fd(5). Resolve self after
                // fork, before applying the child's Landlock rules.
                // Linux open(2) O_RDONLY, checked by mount_read_is_local_to_df.
                const O_RDONLY: i32 = 0;
                let fd = open(path.as_ptr(), O_RDONLY);
                if fd < 0 {
                    return Err(io::Error::last_os_error());
                }
                let table = OwnedFd::from_raw_fd(fd);
                add_rule(&rules, table.as_raw_fd(), access)?;
            }
            restrict(&rules)
        });
    }
    Ok(cmd)
}
