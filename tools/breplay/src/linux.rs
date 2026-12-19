//! Linux only. Use the same session, caps, and PTY driver as bcapture.
use crate::terminal;
use bu_case::Case;
use bu_sys::Resource;
pub use bu_sys::{kill_process_group, nonblocking};
use std::{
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

pub fn command(binary: &Path, dir: &Path, case: &Case, program: &str) -> io::Result<Command> {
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
    bu_sys::prepare_case_child(
        &mut cmd,
        &[
            (Resource::CpuSeconds, 2),
            (Resource::FileSize, 16 << 20),
            (Resource::ProcessCount, 16),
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
    if crate::identity(program) {
        for path in ["/etc/passwd", "/etc/group"] {
            allow(&rules, Path::new(path), READ_FILE)?;
        }
    }
    if program == "hostname" {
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
    for device in ["/dev/null", "/dev/tty"] {
        let file = libbreenix::fs::File::open(device, libbreenix::fs::O_PATH)
            .map_err(|e| io::Error::other(format!("open Landlock path {device}: {e}")))?;
        allow_fd(
            &rules,
            Path::new(device),
            file.fd().raw() as i32,
            READ_FILE | WRITE_FILE,
        )?;
    }
    // Native dynamic loaders need their shared libraries. Keep them read-only.
    for path in ["/lib", "/lib64", "/usr/lib"] {
        if Path::new(path).is_dir() {
            allow(&rules, Path::new(path), READ_FILE | READ_DIR | EXECUTE)?;
        }
    }
    let proc_entry = match (program, case.id.as_str()) {
        // The UDP leaf is regenerated. Grant file reads beneath this
        // child's network view, without directory enumeration.
        ("ss", "bound") => Some((c"/proc/self/net", READ_FILE)),
        ("df", _) => Some((c"/proc/self/mounts", READ_FILE)),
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
            if prctl(NO_NEW_PRIVS, 1usize, 0usize, 0usize, 0usize) < 0
                || syscall(RESTRICT, rules.as_raw_fd(), 0u32) < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(cmd)
}
