//! Namespace cases for the users suite (K48 phase a): the links in
//! /proc/<pid>/ns (namespaces(7)), ioctl_ns(2), and setns(2) into the
//! initial namespaces. Numbers and constants are the rust-lang libc crate's;
//! NSFS_MAGIC is statfs(2)'s.
use super::{
    as_account, as_user, chdir, close, cpath, mkdir, ok, open, pid, refused, sc, stat, wait, want, Dir,
    A, CLONE_FS, EACCES, EPERM, ESRCH, O_CLOEXEC, O_RDONLY, O_RDWR, O_WRONLY, SIGCHLD,
};
use breenix_suite::suite::CaseResult;
use libbreenix::process::{self, ForkResult};
use libbreenix::syscall::nr;
use std::os::unix::ffi::OsStrExt;

const EBADF: i64 = 9;
const EFAULT: i64 = 14;
const ENOENT: i64 = 2;
const ENOTDIR: i64 = 20;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const ELOOP: i64 = 40;
const EUSERS: i64 = 87;

const AT_FDCWD: u64 = (-100i64) as u64;
const O_NOFOLLOW: u64 = if cfg!(target_arch = "aarch64") { 0o100000 } else { 0o400000 };
const O_PATH: u64 = 0o10000000;
const F_GETFD: u64 = 1;
const F_GETFL: u64 = 3;
const FD_CLOEXEC: i64 = 1;
const W_OK: u64 = 2;
const NSFS_MAGIC: u64 = 0x6e73_6673;
#[cfg(target_arch = "x86_64")]
const STATFS: u64 = 137;
#[cfg(target_arch = "aarch64")]
const STATFS: u64 = 43;
#[cfg(target_arch = "x86_64")]
const CHROOT: u64 = 161;
#[cfg(target_arch = "aarch64")]
const CHROOT: u64 = 51;

/// ioctl_ns(2).
const NS_GET_USERNS: u64 = 0xb701;
const NS_GET_PARENT: u64 = 0xb702;
const NS_GET_NSTYPE: u64 = 0xb703;
const NS_GET_OWNER_UID: u64 = 0xb704;

const NEWNS: u64 = 0x0002_0000;
const NEWTIME: u64 = 0x80;
const NEWUSER: u64 = 0x1000_0000;
const NEWUTS: u64 = 0x0400_0000;
const NEWIPC: u64 = 0x0800_0000;

/// Each link, the type its text gives, and its CLONE_NEW* flag.
const LINKS: [(&str, &str, u64); 10] = [
    ("cgroup", "cgroup", 0x0200_0000),
    ("ipc", "ipc", NEWIPC),
    ("mnt", "mnt", NEWNS),
    ("net", "net", 0x4000_0000),
    ("pid", "pid", 0x2000_0000),
    ("pid_for_children", "pid", 0x2000_0000),
    ("time", "time", NEWTIME),
    ("time_for_children", "time", NEWTIME),
    ("user", "user", NEWUSER),
    ("uts", "uts", NEWUTS),
];

/// A descriptor closed when the case ends however it ends.
struct Owned(i64);

impl Drop for Owned {
    fn drop(&mut self) {
        close(self.0);
    }
}

fn link(name: &str) -> String { format!("/proc/self/ns/{name}") }

fn open_link(name: &str) -> Result<Owned, String> {
    ok(&format!("open ns/{name}"), open(&link(name), O_RDONLY | O_CLOEXEC, 0)).map(Owned)
}

fn readlink(path: &str) -> Result<String, i64> {
    let path = cpath(path);
    let mut buf = [0u8; 128];
    let n = sc(nr::READLINKAT, &[AT_FDCWD, path.as_ptr() as u64, buf.as_mut_ptr() as u64, buf.len() as u64]);
    if n < 0 { Err(n) } else { Ok(String::from_utf8_lossy(&buf[..n as usize]).into_owned()) }
}

fn ioctl(fd: i64, request: u64, arg: u64) -> i64 { sc(nr::IOCTL, &[fd as u64, request, arg]) }

fn setns(fd: i64, nstype: u64) -> i64 { sc(nr::SETNS, &[fd as u64, nstype]) }

fn pidfd(pid: i32) -> Result<Owned, String> {
    ok("pidfd_open", sc(nr::PIDFD_OPEN, &[pid as u64, 0])).map(Owned)
}

/// The `ino` field of the descriptor's proc_pid_fdinfo(5) entry.
fn fdinfo_inode(fd: &Owned) -> Result<u64, String> {
    let path = format!("/proc/self/fdinfo/{}", fd.0);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("reading {path}: {e}"))?;
    let ino = text.lines().find_map(|line| line.strip_prefix("ino:")).and_then(|ino| ino.trim().parse().ok());
    ino.ok_or_else(|| format!("{path} has no inode number: {text:?}"))
}

/// The names getdents64 lists in `dir`, sorted, or the errno.
fn names_in(dir: &str) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("listing {dir}: {e}"))? {
        let entry = entry.map_err(|e| format!("listing {dir}: {e}"))?;
        want(entry.file_type().is_ok_and(|kind| kind.is_symlink()), format!("{:?} is a link", entry.file_name()))?;
        names.push(String::from_utf8_lossy(entry.file_name().as_bytes()).into_owned());
    }
    names.sort();
    Ok(names)
}

/// namespaces(7): ten links, each reading `type:[inode]` and naming a
/// read-only nsfs file whose st_dev and st_ino are the same for each process.
/// A descriptor's fdinfo gives that st_ino too. Another user's links are
/// private.
pub(super) fn links() -> CaseResult {
    let listed = names_in("/proc/self/ns")?;
    want(listed.iter().map(String::as_str).eq(LINKS.iter().map(|l| l.0)), format!("/proc/self/ns lists {listed:?}"))?;
    let mut nodes = Vec::new();
    for (name, kind, _) in LINKS {
        let (own, init) = (stat(&link(name))?, stat(&format!("/proc/1/ns/{name}"))?);
        want(own.st_mode == 0o100444, format!("{name}: mode {:o}", own.st_mode))?;
        want((own.st_dev, own.st_ino) == (init.st_dev, init.st_ino), format!("{name}: init's namespace differs"))?;
        let text = readlink(&link(name)).map_err(|e| format!("readlink {name}: {e}"))?;
        want(text == format!("{kind}:[{}]", own.st_ino), format!("{name} reads {text:?}, inode {}", own.st_ino))?;
        for (how, flags) in [("open", O_RDONLY), ("O_PATH", O_PATH)] {
            let fd = Owned(ok(&format!("{how} ns/{name}"), open(&link(name), flags | O_CLOEXEC, 0))?);
            let shown = fdinfo_inode(&fd)?;
            want(shown == own.st_ino, format!("{name} ({how}): fdinfo inode {shown}, st_ino {}", own.st_ino))?;
        }
        if !name.ends_with("_for_children") {
            nodes.push(own.st_ino);
        }
    }
    nodes.sort_unstable();
    nodes.dedup();
    want(nodes.len() == 8, format!("eight namespaces have {} inodes", nodes.len()))?;

    let uts = link("uts");
    refused("an unknown link", open("/proc/self/ns/zzz", O_RDONLY, 0), ENOENT)?;
    refused("a name below a link", open(&format!("{uts}/x"), O_RDONLY, 0), ENOTDIR)?;
    refused("open with O_NOFOLLOW", open(&uts, O_RDONLY | O_NOFOLLOW, 0), ELOOP)?;
    refused("open for writing", open(&uts, O_WRONLY, 0), EPERM)?;
    refused("open for reading and writing", open(&uts, O_RDWR, 0), EPERM)?;
    let path = cpath(&uts);
    refused("access W_OK", sc(nr::FACCESSAT, &[AT_FDCWD, path.as_ptr() as u64, W_OK]), EPERM)?;
    let mut fs = [0u64; 32];
    ok("statfs", sc(STATFS, &[path.as_ptr() as u64, fs.as_mut_ptr() as u64]))?;
    want(fs[0] == NSFS_MAGIC, format!("statfs type {:#x}", fs[0]))?;

    let fd = open_link("uts")?;
    fs[0] = 0;
    ok("fstatfs", sc(nr::FSTATFS, &[fd.0 as u64, fs.as_mut_ptr() as u64]))?;
    want(fs[0] == NSFS_MAGIC, format!("fstatfs type {:#x}", fs[0]))?;
    let mut byte = 0u8;
    refused("read", sc(nr::READ, &[fd.0 as u64, &mut byte as *mut u8 as u64, 1]), EINVAL)?;
    let shown = readlink(&format!("/proc/self/fd/{}", fd.0)).map_err(|e| format!("readlink fd: {e}"))?;
    want(shown == readlink(&uts).unwrap_or_default(), format!("the descriptor's link reads {shown:?}"))?;
    let by_path = Owned(ok("open O_PATH", open(&uts, O_PATH | O_CLOEXEC, 0))?);
    refused("ioctl on an O_PATH descriptor", ioctl(by_path.0, NS_GET_NSTYPE, 0), EBADF)?;
    refused("setns on an O_PATH descriptor", setns(by_path.0, 0), EBADF)?;

    as_user(A, || {
        want(readlink("/proc/self/ns/uts").is_ok(), "a user reads their own link")?;
        refused("a user opening root's link", open("/proc/1/ns/uts", O_RDONLY, 0), EACCES)?;
        refused("a user opening root's ns directory", open("/proc/1/ns", O_RDONLY, 0), EACCES)?;
        want(readlink("/proc/1/ns/uts") == Err(-EACCES), "a user reading root's link gets EACCES")
    })
}

/// ioctl_ns(2): the type, the owning user namespace and its owner, and the
/// refusals an initial namespace gives.
pub(super) fn ioctls() -> CaseResult {
    let user_ino = stat(&link("user"))?.st_ino;
    for (name, kind, flag) in LINKS {
        let fd = open_link(name)?;
        let got = ioctl(fd.0, NS_GET_NSTYPE, 0);
        want(got == flag as i64, format!("{name}: NS_GET_NSTYPE gave {got:#x}"))?;
        let parent = if matches!(kind, "pid" | "user") { EPERM } else { EINVAL };
        refused(&format!("{name}: NS_GET_PARENT"), ioctl(fd.0, NS_GET_PARENT, 0), parent)?;
        let mut uid = 77u32;
        let owner = ioctl(fd.0, NS_GET_OWNER_UID, &mut uid as *mut u32 as u64);
        if kind == "user" {
            refused("user: NS_GET_USERNS", ioctl(fd.0, NS_GET_USERNS, 0), EPERM)?;
            want(owner == 0 && uid == 0, format!("NS_GET_OWNER_UID gave {owner}, uid {uid}"))?;
            refused("NS_GET_OWNER_UID to a bad address", ioctl(fd.0, NS_GET_OWNER_UID, 8), EFAULT)?;
        } else {
            refused(&format!("{name}: NS_GET_OWNER_UID"), owner, EINVAL)?;
            let user = Owned(ok("NS_GET_USERNS", ioctl(fd.0, NS_GET_USERNS, 0))?);
            want(sc(nr::FCNTL, &[user.0 as u64, F_GETFD]) == FD_CLOEXEC, "the new descriptor is close-on-exec")?;
            want(sc(nr::FCNTL, &[user.0 as u64, F_GETFL]) & 3 == 0, "the new descriptor is read-only")?;
            want(ioctl(user.0, NS_GET_NSTYPE, 0) == NEWUSER as i64, "it names a user namespace")?;
            let ino = stat(&format!("/proc/self/fd/{}", user.0))?.st_ino;
            want(ino == user_ino, format!("{name}: owned by user namespace {ino}, not {user_ino}"))?;
        }
        refused("an unknown request", ioctl(fd.0, 0xb7ff, 0), ENOTTY)?;
    }
    let null = Owned(ok("open /dev/null", open("/dev/null", O_RDONLY | O_CLOEXEC, 0))?);
    refused("NS_GET_NSTYPE on /dev/null", ioctl(null.0, NS_GET_NSTYPE, 0), ENOTTY)?;
    Ok(())
}

/// setns(2) through a namespace file and through a pidfd: root joins each
/// initial namespace but the user one, and a user is refused.
pub(super) fn joins() -> CaseResult {
    let init = pidfd(1)?;
    as_account(None, || {
        let mut most = 0;
        for (name, kind, flag) in LINKS {
            let fd = open_link(name)?;
            let other = if flag == NEWUTS { NEWIPC } else { NEWUTS };
            refused(&format!("{name}: another type"), setns(fd.0, other), EINVAL)?;
            refused(&format!("{name}: two types"), setns(fd.0, flag | other), EINVAL)?;
            if kind == "user" {
                refused("user: joining its own", setns(fd.0, 0), EINVAL)?;
                refused("user: joining its own by type", setns(fd.0, flag), EINVAL)?;
            } else {
                ok(&format!("{name}: any type"), setns(fd.0, 0))?;
                ok(&format!("{name}: its type"), setns(fd.0, flag))?;
                most |= flag;
            }
        }
        refused("a closed descriptor", setns(-1, 0), EBADF)?;
        let null = Owned(ok("open /dev/null", open("/dev/null", O_RDONLY | O_CLOEXEC, 0))?);
        refused("a descriptor that names no namespace", setns(null.0, 0), EINVAL)?;
        ok("init's namespaces by pidfd", setns(init.0, most))?;
        refused("init's user namespace by pidfd", setns(init.0, most | NEWUSER), EINVAL)?;
        refused("a pidfd with no type", setns(init.0, 0), EINVAL)?;
        refused("a pidfd with an unknown flag", setns(init.0, NEWUTS | 1), EINVAL)?;
        let gone = match process::fork().map_err(|e| format!("fork: {e:?}"))? {
            ForkResult::Child => process::exit(0),
            ForkResult::Parent(child) => {
                let fd = pidfd(child.raw() as i32)?;
                wait(child.raw() as i32)?;
                fd
            }
        };
        refused("a reaped process", setns(gone.0, NEWUTS), ESRCH)
    })?;
    as_user(A, || {
        for (name, kind, flag) in LINKS {
            let fd = open_link(name)?;
            refused(&format!("{name}: a user joining"), setns(fd.0, flag), if kind == "user" { EINVAL } else { EPERM })?;
        }
        refused("a user joining by their own pidfd", setns(pidfd(pid())?.0, NEWUTS), EPERM)?;
        refused("a user joining by root's pidfd", setns(init.0, NEWUSER), EPERM)
    })
}

/// setns(2)'s conditions on the caller: joining the mount namespace makes
/// its root the caller's root and working directory, a process that shares
/// those with another may not, and a threaded process may not join a time
/// namespace.
pub(super) fn caller_state() -> CaseResult {
    let dir = Dir::new("setns-root", 0o755, 0, 0)?;
    ok("mkdir", mkdir(&dir.path("inner"), 0o755))?;
    as_account(None, || {
        let (mnt, uts) = (open_link("mnt")?, open_link("uts")?);
        let root = cpath(&dir.path(""));
        ok("chroot", sc(CHROOT, &[root.as_ptr() as u64]))?;
        ok("chdir", chdir("/inner"))?;
        ok("joining uts", setns(uts.0, 0))?;
        want(cwd()? == "/inner", "joining a uts namespace left the working directory")?;
        refused("the outer /etc/passwd inside the chroot", open("/etc/passwd", O_RDONLY, 0), ENOENT)?;
        ok("joining mnt", setns(mnt.0, 0))?;
        want(cwd()? == "/", format!("the working directory is {:?}", cwd()?))?;
        let passwd = Owned(ok("the outer /etc/passwd", open("/etc/passwd", O_RDONLY | O_CLOEXEC, 0))?);
        want(passwd.0 >= 0, "the namespace's root is the root")
    })?;
    as_account(None, || {
        let (mnt, time, uts) = (open_link("mnt")?, open_link("time")?, open_link("uts")?);
        ok("chdir", chdir("/tmp"))?;
        let mut hold = [0i32; 2];
        ok("pipe2", sc(nr::PIPE2, &[hold.as_mut_ptr() as u64, 0]))?;
        let sharer = sc(nr::CLONE, &[CLONE_FS | SIGCHLD, 0, 0, 0, 0]);
        if sharer == 0 {
            close(hold[1] as i64);
            let mut byte = 0u8;
            sc(nr::READ, &[hold[0] as u64, &mut byte as *mut u8 as u64, 1]);
            process::exit(0);
        }
        ok("clone(CLONE_FS)", sharer)?;
        let shared = refused("joining mnt while sharing CLONE_FS", setns(mnt.0, 0), EINVAL)
            .and_then(|()| ok("joining time while sharing CLONE_FS", setns(time.0, 0)).map(|_| ()));
        close(hold[1] as i64);
        close(hold[0] as i64);
        wait(sharer as i32)?;
        shared?;
        let (release, held) = std::sync::mpsc::channel::<()>();
        let thread = std::thread::spawn(move || { let _ = held.recv(); });
        let threaded = refused("a threaded process joining mnt", setns(mnt.0, 0), EINVAL)
            .and_then(|()| refused("a threaded process joining time", setns(time.0, 0), EUSERS))
            .and_then(|()| ok("a threaded process joining uts", setns(uts.0, 0)).map(|_| ()));
        drop(release);
        let _ = thread.join();
        threaded?;
        want(cwd()? == "/tmp", "a refused join left the working directory")
    })
}

fn cwd() -> Result<String, String> {
    let mut buf = [0u8; 256];
    let n = ok("getcwd", sc(nr::GETCWD, &[buf.as_mut_ptr() as u64, buf.len() as u64]))? as usize;
    Ok(String::from_utf8_lossy(&buf[..n.saturating_sub(1)]).into_owned())
}
