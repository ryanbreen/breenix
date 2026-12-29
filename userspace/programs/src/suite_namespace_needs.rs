//! Namespace cases for the users suite (K48 phases a and b): the links in
//! /proc/<pid>/ns (namespaces(7)), ioctl_ns(2), setns(2), unshare(2), clone(2)'s
//! flags, and pivot_root(2). Numbers and constants are the rust-lang libc crate's;
//! NSFS_MAGIC is statfs(2)'s.
use super::suite_mount::{mount, umount, Mounted};
use super::{
    as_account, as_user, chdir, close, cpath, mkdir, ok, open, pid, refused, sc, stat, wait, want, Checked, Dir,
    A, CLONE_FS, EACCES, EPERM, ESRCH, O_CLOEXEC, O_RDONLY, O_RDWR, O_WRONLY, SIGCHLD,
};
use breenix_suite::suite::{CaseError, CaseResult};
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

// ---------------------------------------------------------------------------
// Namespaces of a process's own (phase b): unshare(2), clone(2)'s flags,
// setns(2) between namespaces, and pivot_root(2).

#[cfg(target_arch = "x86_64")]
const UNSHARE: u64 = 272;
#[cfg(target_arch = "aarch64")]
const UNSHARE: u64 = 97;
#[cfg(target_arch = "x86_64")]
const PIVOT_ROOT: u64 = 155;
#[cfg(target_arch = "aarch64")]
const PIVOT_ROOT: u64 = 41;

const EBUSY: i64 = 16;
const CLONE_SYSVSEM: u64 = 0x0004_0000;
const MS_BIND: u64 = 0x1000;
const MS_REC: u64 = 0x4000;
const MS_PRIVATE: u64 = 1 << 18;
const MNT_DETACH: u32 = 2;
const IPC_CREAT: u64 = 0o1000;
const IPC_RMID: u64 = 0;

/// The kinds a process can have of its own, and the link of each.
const OWN: [(&str, u64); 3] = [("mnt", NEWNS), ("uts", NEWUTS), ("ipc", NEWIPC)];

fn unshare(flags: u64) -> i64 { sc(UNSHARE, &[flags]) }

fn pivot_root(new_root: &str, put_old: &str) -> i64 {
    let (new_root, put_old) = (cpath(new_root), cpath(put_old));
    sc(PIVOT_ROOT, &[new_root.as_ptr() as u64, put_old.as_ptr() as u64])
}

/// clone(2) with `flags` is refused with `errno`. A child it makes all the
/// same ends at once.
fn clone_refused(what: &str, flags: u64, errno: i64) -> Checked {
    let child = sc(nr::CLONE, &[flags | SIGCHLD, 0, 0, 0, 0]);
    if child == 0 {
        process::exit(0);
    }
    refused(&format!("clone: {what}"), child, errno)
}

fn node_name() -> Result<String, String> {
    let mut names = [0u8; 65 * 6];
    ok("uname", sc(nr::UNAME, &[names.as_mut_ptr() as u64]))?;
    let node = &names[65..130];
    Ok(String::from_utf8_lossy(node.split(|byte| *byte == 0).next().unwrap_or_default()).into_owned())
}

fn set_node_name(name: &str) -> i64 { sc(nr::SETHOSTNAME, &[name.as_ptr() as u64, name.len() as u64]) }

/// The mounts of `process` as proc_pid_mounts(5) lists them.
fn mounts_of(process: &str) -> Result<String, String> {
    let path = format!("/proc/{process}/mounts");
    std::fs::read_to_string(&path).map_err(|e| format!("reading {path}: {e}"))
}

/// The inode number of `process`'s namespace `name`.
fn inode_of(process: &str, name: &str) -> Result<u64, String> { Ok(stat(&format!("/proc/{process}/ns/{name}"))?.st_ino) }

/// A process of root's that has run `setup` and waits. It is in the namespaces
/// `setup` left it in.
fn hold(setup: impl FnOnce() -> Checked) -> Result<super::Holder, CaseError> {
    super::Holder::start_with(None, || setup().map(|()| String::new())).map(|(holder, _)| holder)
}

/// Try for five seconds: an ended namespace is taken apart soon after its last
/// holder goes, and not before that holder's own call returns.
fn soon(what: &str, mut done: impl FnMut() -> bool) -> Checked {
    for _ in 0..500 {
        if done() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Err(format!("{what}: not after five seconds"))
}

/// unshare(2) and clone(2)'s flags: a new namespace has a number of its own,
/// is inherited, and is described as the initial ones are. The kinds that Breenix
/// does not have, a flag that is none, and the pairs clone(2) rules out are EINVAL,
/// and a user gets EPERM. `suite_own_namespaces` has the user and the PID kind.
pub(super) fn own_namespaces() -> CaseResult {
    let mut before = Vec::new();
    for (name, _) in OWN {
        before.push(inode_of("self", name)?);
    }
    as_account(None, || {
        ok("unshare(0)", unshare(0))?;
        ok("unshare(CLONE_FS)", unshare(CLONE_FS))?;
        for (name, _, flag) in LINKS.iter().filter(|link| matches!(link.1, "cgroup" | "net" | "time")) {
            refused(&format!("unshare: {name}"), unshare(*flag), EINVAL)?;
            refused(&format!("unshare: {name} with uts"), unshare(*flag | NEWUTS), EINVAL)?;
            if *flag != NEWTIME {
                clone_refused(name, *flag, EINVAL)?;
            }
        }
        refused("unshare: an exit signal", unshare(SIGCHLD), EINVAL)?;
        clone_refused("CLONE_NEWNS | CLONE_FS", NEWNS | CLONE_FS, EINVAL)?;
        clone_refused("CLONE_NEWIPC | CLONE_SYSVSEM", NEWIPC | CLONE_SYSVSEM, EINVAL)?;

        let mut seen = Vec::new();
        for ((name, flag), initial) in OWN.into_iter().zip(before.iter().copied()) {
            want(inode_of("self", name)? == initial, format!("{name}: a refused call made a namespace"))?;
            ok(&format!("unshare {name}"), unshare(flag))?;
            let own = inode_of("self", name)?;
            want(own != initial && !seen.contains(&own), format!("{name}: inode {own}, initial {initial}"))?;
            want(inode_of("1", name)? == initial, format!("{name}: init's namespace changed"))?;
            want(readlink(&link(name)) == Ok(format!("{name}:[{own}]")), format!("{name}: its link's text"))?;
            let fd = open_link(name)?;
            want(ioctl(fd.0, NS_GET_NSTYPE, 0) == flag as i64, format!("{name}: NS_GET_NSTYPE"))?;
            refused(&format!("{name}: NS_GET_PARENT"), ioctl(fd.0, NS_GET_PARENT, 0), EINVAL)?;
            let user = Owned(ok("NS_GET_USERNS", ioctl(fd.0, NS_GET_USERNS, 0))?);
            want(stat(&format!("/proc/self/fd/{}", user.0))?.st_ino == inode_of("1", "user")?, "its owner")?;
            seen.push(own);
        }
        let parent = pid();
        let same = |child: &str| -> Result<Vec<bool>, String> {
            OWN.iter().map(|(name, _)| Ok(inode_of(child, name)? == inode_of(&parent.to_string(), name)?)).collect()
        };
        as_account(None, || want(same("self")? == [true; 3], "fork keeps the namespaces")).map_err(text)?;
        let child = sc(nr::CLONE, &[NEWNS | NEWIPC | SIGCHLD, 0, 0, 0, 0]);
        if child == 0 {
            let right = same("self").is_ok_and(|same| same == [false, true, false]);
            process::exit(if right { 0 } else { 1 });
        }
        ok("clone(CLONE_NEWNS | CLONE_NEWIPC)", child)?;
        want(wait(child as i32)? == 0, "clone gives the child new mount and ipc namespaces and the parent's uts one")
    })?;
    as_user(A, || {
        for (name, flag) in OWN {
            refused(&format!("{name}: a user's unshare"), unshare(flag), EPERM)?;
            clone_refused(&format!("a user's {name}"), flag, EPERM)?;
        }
        refused("a user's pivot_root", pivot_root("/", "/"), EPERM)?;
        ok("a user's unshare(CLONE_FS)", unshare(CLONE_FS)).map(|_| ())
    })
}

fn text(error: CaseError) -> String {
    match error {
        CaseError::Fail(message) | CaseError::Skip(message) => message,
    }
}

/// uts_namespaces(7): the host name starts as a copy, and each side then sets
/// its own; setns moves a process between them.
pub(super) fn own_uts() -> CaseResult {
    let outer = node_name()?;
    let inside = {
        let outer = outer.clone();
        hold(move || {
            ok("unshare", unshare(NEWUTS))?;
            want(node_name()? == outer, "the new namespace starts with the same name")?;
            ok("sethostname", set_node_name("inside")).map(|_| ())
        })?
    };
    want(node_name()? == outer, "the name outside did not change")?;
    as_account(None, || {
        let own = open_link("uts")?;
        ok("joining by pidfd", setns(pidfd(inside.pid)?.0, NEWUTS))?;
        want(node_name()? == "inside", format!("the name inside is {:?}", node_name()?))?;
        let proc = std::fs::read_to_string("/proc/sys/kernel/hostname").map_err(|e| format!("hostname: {e}"))?;
        want(proc == "inside\n", format!("/proc/sys/kernel/hostname inside is {proc:?}"))?;
        ok("going back", setns(own.0, NEWUTS))?;
        want(node_name()? == outer, format!("the name outside is {:?}", node_name()?))
    })?;
    inside.finish()
}

/// ipc_namespaces(7): System V objects and POSIX message queues are found only
/// in the namespace they were made in, and end with it.
pub(super) fn own_ipc() -> CaseResult {
    as_account(None, || {
        ok("unshare", unshare(NEWIPC))?;
        let key = 0x4b48_0000 + pid() as u64;
        let queue = cpath("ns-own-ipc");
        let get = |flags: u64| {
            let create = if flags == 0 { 0 } else { super::O_CREAT };
            let mq = sc(nr::MQ_OPEN, &[queue.as_ptr() as u64, O_RDWR | create, 0o600, 0]);
            [
                ("msgget", sc(nr::MSGGET, &[key, flags | 0o600])),
                ("semget", sc(nr::SEMGET, &[key, 1, flags | 0o600])),
                ("shmget", sc(nr::SHMGET, &[key, 4096, flags | 0o600])),
                ("mq_open", mq),
            ]
        };
        let made = get(IPC_CREAT);
        for (call, id) in made {
            ok(&format!("{call}, to create"), id)?;
        }
        close(made[3].1);
        let absent = |place: &str| -> Checked {
            get(0).into_iter().try_for_each(|(call, id)| refused(&format!("{call} {place}"), id, ENOENT))
        };
        let own = open_link("ipc")?;
        ok("unshare again", unshare(NEWIPC))?;
        absent("in a second namespace")?;
        ok("init's namespace", setns(pidfd(1)?.0, NEWIPC))?;
        absent("in the initial namespace")?;
        ok("going back", setns(own.0, 0))?;
        let found = get(0);
        close(found[3].1);
        want(found[..3] == made[..3], format!("found {found:?}, made {made:?}"))?;
        ok("mq_open", found[3].1)?;
        ok("semctl", sc(nr::SEMCTL, &[made[1].1 as u64, 0, IPC_RMID, 0]))?;
        refused("semget after IPC_RMID", get(0)[1].1, ENOENT)
    })
}

/// mount_namespaces(7): the mounts start as a copy, and a mount or an unmount
/// on one side is not seen on the other, nor in the lists of /proc/<pid>.
pub(super) fn own_mounts() -> CaseResult {
    let dir = Dir::new("ns-mounts", 0o755, 0, 0)?;
    let (shared, private) = (dir.path("shared"), dir.path("private"));
    for path in [&shared, &private] {
        ok("mkdir", mkdir(path, 0o755))?;
    }
    let outside = Mounted::tmpfs(shared.clone(), 0, "")?;
    super::make_file(&outside.path("file"), b"both")?;
    let inside = {
        let (shared, private) = (shared.clone(), private.clone());
        hold(move || {
            ok("chdir", chdir(&shared))?;
            ok("unshare", unshare(NEWNS))?;
            want(cwd()? == shared, format!("the working directory is {:?}", cwd()?))?;
            // What unshare(1) does, and `unshare --mount-proc`.
            ok("making the mounts private", mount("none", "/", "", MS_REC | MS_PRIVATE, ""))?;
            ok("mounting proc", mount("proc", "/proc", "proc", 0, ""))?;
            ok("mount", mount("inner", &private, "tmpfs", 0, ""))?;
            super::make_file(&format!("{private}/secret"), b"inside")?;
            want(mounts_of("self")?.contains(&private), "its list has the mount")
        })?
    };
    let holder = inside.pid.to_string();
    refused("the inner mount's file, outside", super::try_open(&format!("{private}/secret"), O_RDONLY), ENOENT)?;
    want(!mounts_of("self")?.contains(&private), "the outer list has the inner mount")?;
    want(mounts_of(&holder)?.contains(&private), "the holder's list lacks its mount")?;
    let info = |process: &str| std::fs::read_to_string(format!("/proc/{process}/mountinfo")).map_err(|e| format!("mountinfo: {e}"));
    let point = format!(" {private} ");
    want(info(&holder)?.contains(&point) && !info("self")?.contains(&point), "mountinfo follows the process")?;
    want(info(&holder)?.contains(&format!(" {shared} ")), "the copy has the mount made before it")?;
    // The two namespaces show one filesystem.
    super::make_file(&outside.path("later"), b"seen")?;
    let through = std::fs::read(format!("/proc/{holder}/root{shared}/later")).map_err(|e| format!("through root: {e}"))?;
    want(through == b"seen", "a file made outside is read inside")?;
    let through = std::fs::read(format!("/proc/{holder}/root{private}/secret")).map_err(|e| format!("through root: {e}"))?;
    want(through == b"inside", "/proc/<pid>/root leads into the process's namespace")?;
    // A mount of another namespace is not changed from here, and a directory
    // covered there is not removed.
    refused("umount through /proc/<pid>/root", umount(&format!("/proc/{holder}/root{private}"), 0), EINVAL)?;
    refused("rmdir of a directory mounted on inside", super::rmdir(&private), EBUSY)?;
    outside.unmount()?;
    let kept = std::fs::read(format!("/proc/{holder}/root{shared}/file")).map_err(|e| format!("after umount: {e}"))?;
    want(kept == b"both", "the inner copy keeps the filesystem after the outer unmount")?;
    as_account(None, || {
        ok("joining by pidfd", setns(pidfd(inside.pid)?.0, NEWNS))?;
        want(cwd()? == "/", "setns moves to the namespace's root")?;
        ok("the inner file", super::try_open(&format!("{private}/secret"), O_RDONLY))?;
        ok("umount inside", umount(&private, 0))?;
        refused("the inner file, unmounted", super::try_open(&format!("{private}/secret"), O_RDONLY), ENOENT)?;
        ok("binding from a copy whose original has gone", mount(&shared, &private, "", MS_BIND, ""))?;
        ok("the bound file", super::try_open(&format!("{private}/file"), O_RDONLY))?;
        ok("umount the bind", umount(&private, 0)).map(|_| ())
    })?;
    want(!mounts_of(&holder)?.contains(&private), "an unmount by one member is seen by the other")?;
    // chroot(2): proc mounted in the new root does not lead out of it.
    let proc = format!("{private}/proc");
    ok("mkdir", mkdir(&proc, 0o755))?;
    as_account(None, || {
        ok("unshare", unshare(NEWNS))?;
        ok("mounting proc in the new root", mount("proc", &proc, "proc", 0, ""))?;
        ok("chdir", chdir(&format!("{proc}/self")))?;
        want(cwd()? == format!("{proc}/{}", pid()), format!("the working directory is {:?}", cwd()?))?;
        ok("chdir", chdir("../.."))?;
        want(cwd()? == private, format!("above proc is {:?}", cwd()?))?;
        let root = cpath(&private);
        ok("chroot", sc(CHROOT, &[root.as_ptr() as u64]))?;
        ok("chdir", chdir("/proc"))?;
        let held = Owned(ok("open", open(".", O_RDONLY | O_CLOEXEC, 0))?);
        for path in ["../etc/passwd", "/proc/self/root/../etc/passwd", "/proc/self/cwd/../etc/passwd"] {
            refused(path, super::try_open(path, O_RDONLY), ENOENT)?;
        }
        let holder = format!("/proc/{holder}/root/etc/passwd");
        refused("another namespace's root, from a new root", super::try_open(&holder, O_RDONLY), ENOENT)?;
        ok("fchdir", sc(nr::FCHDIR, &[held.0 as u64]))?;
        ok("chdir", chdir(".."))?;
        want(cwd()? == "/", format!("above the held proc is {:?}", cwd()?))
    })?;
    soon("the new root's namespace ends", || super::rmdir(&proc) == 0)?;
    inside.finish()?;
    soon("the namespace's end uncovers the directory", || super::rmdir(&shared) == 0)?;
    Ok(())
}

/// pivot_root(2): the new root, the old one below it, and its detachment, with
/// the restrictions the page lists. The rest of the system keeps its root.
pub(super) fn pivots() -> CaseResult {
    let dir = Dir::new("ns-pivot", 0o755, 0, 0)?;
    let new = dir.path("new");
    ok("mkdir", mkdir(&new, 0o755))?;
    refused("pivot_root in the initial namespace", pivot_root("/tmp", "/tmp"), EINVAL)?;
    as_account(None, || {
        ok("unshare", unshare(NEWNS))?;
        refused("a new root that is not a mount", pivot_root(&new, &new), EINVAL)?;
        ok("mount", mount("root", &new, "tmpfs", 0, ""))?;
        for name in ["old", "proc", "other"] {
            ok("mkdir", mkdir(&format!("{new}/{name}"), 0o755))?;
        }
        super::make_file(&format!("{new}/marker"), b"new root")?;
        // EBUSY on the current root's own mount.
        let outside = pivot_root(&new, "/tmp");
        want([-EBUSY, -EINVAL].contains(&outside), format!("an old place outside the new root gave {outside}"))?;
        refused("an old place that is a file", pivot_root(&new, &format!("{new}/marker")), ENOTDIR)?;
        refused("an old place that is absent", pivot_root(&new, &format!("{new}/none")), ENOENT)?;
        ok("mounting proc", mount("proc", &format!("{new}/proc"), "proc", 0, ""))?;
        ok("pivot_root", pivot_root(&new, &format!("{new}/old")))?;
        ok("chdir", chdir("/"))?;
        ok("the marker", super::try_open("/marker", O_RDONLY))?;
        ok("the old root's file", super::try_open("/old/etc/passwd", O_RDONLY))?;
        refused("the old root's name", super::try_open("/etc/passwd", O_RDONLY), ENOENT)?;
        let list = mounts_of("self")?;
        want(list.lines().any(|line| line.split(' ').nth(1) == Some("/old")), format!("the mounts are {list:?}"))?;
        want(readlink("/proc/self/root") == Ok("/".into()), "the root is /")?;
        refused("a busy old root", umount("/old", 0), EBUSY)?;
        ok("detaching the old root", umount("/old", MNT_DETACH))?;
        refused("the old root's file, detached", super::try_open("/old/etc/passwd", O_RDONLY), ENOENT)?;
        // `pivot_root . .`, as container runtimes do it.
        ok("mounting another root", mount("again", "/other", "tmpfs", 0, ""))?;
        super::make_file("/other/second", b"second root")?;
        ok("chdir", chdir("/other"))?;
        ok("pivot_root . .", pivot_root(".", "."))?;
        ok("detaching the root stacked there", umount(".", MNT_DETACH))?;
        ok("chdir", chdir("/"))?;
        ok("the second root's file", super::try_open("/second", O_RDONLY))?;
        refused("the first root's file", super::try_open("/marker", O_RDONLY), ENOENT)
    })?;
    // The other processes' root is as it was.
    ok("the system's /etc/passwd", super::try_open("/etc/passwd", O_RDONLY))?;
    want(super::try_open(&format!("/proc/1/root{}", dir.path("new")), O_RDONLY) == 0, "init's root")?;
    soon("the namespace's end uncovers the directory", || super::rmdir(&new) == 0)?;
    Ok(())
}

/// What keeps a namespace: a process, an open namespace file, and a bind mount
/// of one. Its mounts go after the last of them, also when a process in the
/// middle of making some is killed.
pub(super) fn lifetimes() -> CaseResult {
    let dir = Dir::new("ns-life", 0o755, 0, 0)?;
    let (covered, pin) = (dir.path("covered"), dir.path("pin"));
    ok("mkdir", mkdir(&covered, 0o755))?;
    super::make_file(&pin, b"")?;
    let inside = {
        let covered = covered.clone();
        hold(move || {
            ok("unshare", unshare(NEWNS | NEWUTS))?;
            ok("sethostname", set_node_name("pinned"))?;
            ok("mount", mount("inner", &covered, "tmpfs", 0, ""))?;
            super::make_file(&format!("{covered}/file"), b"kept")
        })?
    };
    let enter = |fd: &Owned, kind: &str| {
        as_account(None, || {
            ok(&format!("joining the {kind}"), setns(fd.0, 0))?;
            match kind {
                "uts" => want(node_name()? == "pinned", "the pinned name"),
                _ => ok("the pinned mount's file", super::try_open(&format!("{covered}/file"), O_RDONLY)).map(|_| ()),
            }
        })
    };
    let held = |name: &str| ok("open", open(&format!("/proc/{}/ns/{name}", inside.pid), O_RDONLY | O_CLOEXEC, 0)).map(Owned);
    let (mnt, uts) = (held("mnt")?, held("uts")?);
    let node = stat(&format!("/proc/{}/ns/mnt", inside.pid))?.st_ino;
    // `unshare --mount=FILE` binds the namespace file onto a regular file.
    let source = format!("/proc/{}/ns/mnt", inside.pid);
    refused("binding a namespace file onto a directory", mount(&source, &dir.path(""), "", MS_BIND, ""), ENOTDIR)?;
    refused("binding the caller's own mount namespace", mount("/proc/self/ns/mnt", &pin, "", MS_BIND, ""), EINVAL)?;
    ok("binding the namespace file", mount(&source, &pin, "", MS_BIND, ""))?;
    let pinned = Pinned(&pin);
    inside.finish()?;
    enter(&mnt, "mnt")?;
    enter(&uts, "uts")?;
    drop((mnt, uts));
    // Only the bind holds it now.
    want(stat(&pin)?.st_ino == node, "the bind is the namespace file")?;
    let info = std::fs::read_to_string("/proc/self/mountinfo").map_err(|e| format!("mountinfo: {e}"))?;
    let shown = info.lines().find(|line| line.split(' ').nth(4) == Some(pin.as_str())).unwrap_or_default();
    want(shown.contains(&format!(" mnt:[{node}] ")) && shown.contains(" - nsfs "), format!("mountinfo shows {shown:?}"))?;
    let by_bind = Owned(ok("open the bind", open(&pin, O_RDONLY | O_CLOEXEC, 0))?);
    enter(&by_bind, "mnt")?;
    ok("unmounting the bind", umount(&pin, 0))?;
    drop(pinned);
    std::thread::sleep(std::time::Duration::from_millis(100));
    refused("rmdir while a descriptor holds the namespace", super::rmdir(&covered), EBUSY)?;
    enter(&by_bind, "mnt")?;
    drop(by_bind);
    soon("the last descriptor's close ends the namespace", || super::rmdir(&covered) == 0)?;

    // Killed at different points of making namespaces and mounts, each leaves
    // nothing covered, and the next one is made as ever.
    ok("mkdir", mkdir(&covered, 0o755))?;
    for round in 0..16u64 {
        let ForkResult::Parent(child) = process::fork().map_err(|e| format!("fork: {e:?}"))? else {
            loop {
                unshare(NEWNS | NEWIPC);
                mount("busy", &covered, "tmpfs", 0, "");
                umount(&covered, 0);
            }
        };
        std::thread::sleep(std::time::Duration::from_micros(500 + 700 * round));
        super::kill(child.raw() as i32, super::SIGKILL);
        wait(child.raw() as i32)?;
    }
    as_account(None, || ok("unshare after the kills", unshare(NEWNS | NEWUTS | NEWIPC)).map(|_| ()))?;
    soon("the killed processes' namespaces end", || super::rmdir(&covered) == 0)?;
    Ok(())
}

/// A bound namespace file, unmounted when the case ends however it ends.
struct Pinned<'a>(&'a str);

impl Drop for Pinned<'_> {
    fn drop(&mut self) {
        umount(self.0, 0);
    }
}
