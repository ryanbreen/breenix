//! Mount cases for the users suite: mount(2), umount2(2), tmpfs(5), and
//! proc_pid_mountinfo(5). Each case works on tmpfs mounts of its own under a
//! scratch directory.
use super::{
    as_user, become_account, close, fstatvfs_flags, helper_copy, helper_report, ids, make_file, mkdir, mknod, ok,
    open, pid, readlink, refused, report_is, rmdir, sc, stat, statvfs_flags, try_open, unlink, want, write_fd,
    Checked, Dir, A, EACCES, EPERM, MAP_SHARED, NULL_RDEV, O_CLOEXEC, O_CREAT, O_RDONLY, O_RDWR, O_WRONLY, PROT_READ,
    ST_NODEV, ST_NOSUID, S_IFCHR, UA, UB,
};
use breenix_suite::suite::{CaseError, CaseResult};
use libbreenix::fs::{MNT_DETACH, MS_BIND, MS_MOVE, MS_NODEV, MS_NOEXEC, MS_NOSUID, MS_RDONLY, MS_REMOUNT};
use libbreenix::syscall::nr;

const EBUSY: i64 = 16;
const EEXIST: i64 = 17;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ENOSPC: i64 = 28;
const EROFS: i64 = 30;

/// mknod(2)'s FIFO, and open(2)'s O_PATH.
const S_IFIFO: u32 = 0o010_000;
const O_PATH: u64 = 0o10_000_000;
/// mmap(2)'s PROT_EXEC.
const PROT_EXEC: u64 = 4;
/// statvfs(3)'s f_flag bits: a read-only mount, and one that runs no program.
const ST_RDONLY: u64 = 1;
const ST_NOEXEC: u64 = 8;

pub(super) fn mount(source: &str, target: &str, kind: &str, flags: u64, data: &str) -> i64 {
    let [source, target, kind, data] = [source, target, kind, data].map(super::cpath);
    let at = |text: &std::ffi::CString| text.as_ptr() as u64;
    sc(nr::MOUNT, &[at(&source), at(&target), at(&kind), flags, at(&data)])
}

pub(super) fn umount(target: &str, flags: u32) -> i64 {
    let target = super::cpath(target);
    sc(nr::UMOUNT2, &[target.as_ptr() as u64, u64::from(flags)])
}

/// A mount the case made, detached when the case ends however it ends.
pub(super) struct Mounted(String);

impl Mounted {
    /// The BreenFS volume on the block device `source`.
    pub(super) fn disk(source: &str, at: String, flags: u64) -> Result<Self, String> {
        ok(&format!("mount {source}"), mount(source, &at, "breenfs", flags, ""))?;
        Ok(Self(at))
    }

    pub(super) fn tmpfs(at: String, flags: u64, data: &str) -> Result<Self, String> {
        ok("mount a tmpfs", mount("scratch", &at, "tmpfs", flags, data))?;
        Ok(Self(at))
    }

    pub(super) fn path(&self, name: &str) -> String {
        format!("{}/{name}", self.0)
    }

    fn remount(&self, flags: u64, data: &str) -> i64 {
        mount("", &self.0, "", MS_REMOUNT | flags, data)
    }

    /// Unmount, which must succeed once the case has closed its files.
    pub(super) fn unmount(self) -> Checked {
        ok(&format!("umount {}", self.0), umount(&self.0, 0)).map(|_| ())
    }
}

impl Mounted {
    /// MS_MOVE this mount to `target`.
    fn move_to(mut self, target: String) -> Result<Self, String> {
        ok("move a mount", mount(&self.0, &target, "", MS_MOVE, ""))?;
        self.0 = target;
        Ok(self)
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        umount(&self.0, MNT_DETACH);
    }
}

/// A new directory in `dir` to mount on.
fn point(dir: &Dir, name: &str) -> Result<String, String> {
    let path = dir.path(name);
    ok("mkdir a mount point", mkdir(&path, 0o755))?;
    Ok(path)
}

fn create(path: &str) -> i64 {
    let fd = open(path, O_CREAT | O_WRONLY | O_CLOEXEC, 0o644);
    close(fd);
    fd.min(0)
}

/// The errno of mapping a file PROT_EXEC, or 0.
fn map_executable(path: &str) -> Result<i64, String> {
    const PRIVATE: u64 = MAP_SHARED << 1;
    const PAGE: u64 = 4096;
    let fd = ok("open a program", open(path, O_RDONLY | O_CLOEXEC, 0))?;
    let at = sc(nr::MMAP, &[0, PAGE, PROT_READ | PROT_EXEC, PRIVATE, fd as u64, 0]);
    close(fd);
    if at > 0 {
        sc(nr::MUNMAP, &[at as u64, PAGE]);
    }
    Ok(at.min(0))
}

/// mount(2): what each flag refuses, and what the other flags still allow.
pub(super) fn flags() -> CaseResult {
    let dir = Dir::new("mount-flags", 0o755, 0, 0)?;
    let at = point(&dir, "m")?;
    for (flag, shown) in [(0, 0), (MS_NOSUID, ST_NOSUID), (MS_NODEV, ST_NODEV), (MS_NOEXEC, ST_NOEXEC)] {
        let scratch = Mounted::tmpfs(at.clone(), flag, "mode=755")?;
        let every = ST_RDONLY | ST_NOSUID | ST_NODEV | ST_NOEXEC;
        let flags = statvfs_flags(&at)? & every;
        want(flags == shown, format!("statvfs flags {flags:#x} for mount flags {flag:#x}"))?;
        // The same three files on each mount: what differs is the flag.
        let on_mount = Dir::at(&scratch.path("d"), 0o755, 0, 0)?;
        let device = on_mount.path("null");
        ok("mknod", mknod(&device, S_IFCHR | 0o666, NULL_RDEV))?;
        let program = helper_copy(&on_mount, "p", UB, UB, 0o6755)?;

        let opened = try_open(&device, O_RDWR);
        match flag {
            MS_NODEV => refused("open a device node on a nodev mount", opened, EACCES)?,
            _ => ok("open a device node", opened).map(|_| ())?,
        }
        let mapped = map_executable(&program)?;
        match flag {
            // mmap(2), EPERM: PROT_EXEC of a file on a noexec mount.
            MS_NOEXEC => refused("map a file PROT_EXEC on a noexec mount", mapped, EPERM)?,
            _ => ok("map a file PROT_EXEC", mapped).map(|_| ())?,
        }
        let ran = helper_report(&program, &["p", "ids", "FD"], || become_account(A));
        match (flag, ran) {
            (MS_NOEXEC, Err(CaseError::Fail(message))) => {
                want(message.ends_with("failed with EACCES"), format!("on a noexec mount, {message}"))?
            }
            (MS_NOEXEC, _) => return Err(CaseError::Fail("a program ran from a noexec mount".into())),
            (_, ran) => {
                let effective = if flag == MS_NOSUID { UA } else { UB };
                let what = format!("a set-ID program under mount flags {flag:#x}");
                report_is(&ran?.0, "resuid", &ids([UA, effective, effective]), &what)?;
            }
        }
        drop(on_mount);
        scratch.unmount()?;
    }

    let scratch = Mounted::tmpfs(at.clone(), MS_RDONLY, "")?;
    want(statvfs_flags(&at)? & ST_RDONLY != 0, "statvfs shows a read-only mount as writable")?;
    refused("create on a read-only mount", create(&scratch.path("f")), EROFS)?;
    refused("mkdir on a read-only mount", mkdir(&scratch.path("d"), 0o755), EROFS)?;
    refused("umount2 with an unknown flag", umount(&at, 0x100), EINVAL)?;
    scratch.unmount()?;
    refused("umount of what is no mount", umount(&at, 0), EINVAL)?;
    refused("mount of an unknown filesystem type", mount("none", &at, "no-such-type", 0, ""), ENODEV)?;

    // Mounts are root's: "EPERM The caller does not have the required privileges."
    let scratch = Mounted::tmpfs(at.clone(), 0, "mode=1777")?;
    let free = point(&dir, "free")?;
    as_user(A, || {
        refused("a user's mount", mount("none", &free, "tmpfs", 0, ""), EPERM)?;
        refused("a user's bind", mount(&at, &free, "", MS_BIND, ""), EPERM)?;
        refused("a user's remount", scratch.remount(MS_RDONLY, ""), EPERM)?;
        refused("a user's umount", umount(&at, 0), EPERM)
    })?;
    scratch.unmount().map_err(CaseError::from)
}

/// mount(2), "Changing an existing mount": read-only and back.
pub(super) fn remount() -> CaseResult {
    let dir = Dir::new("mount-remount", 0o755, 0, 0)?;
    let at = point(&dir, "m")?;
    let scratch = Mounted::tmpfs(at.clone(), 0, "size=64k")?;
    let file = scratch.path("f");
    make_file(&file, b"kept")?;

    let writer = ok("open for writing", open(&file, O_WRONLY | O_CLOEXEC, 0))?;
    refused("remount read-only with a file open for writing", scratch.remount(MS_RDONLY, ""), EBUSY)?;
    ok("write after the refused remount", write_fd(writer, b"KEPT"))?;
    close(writer);

    ok("remount read-only", scratch.remount(MS_RDONLY, ""))?;
    refused("open for writing", try_open(&file, O_WRONLY), EROFS)?;
    refused("create", create(&scratch.path("g")), EROFS)?;
    refused("unlink", unlink(&file), EROFS)?;
    let kept = std::fs::read(&file).map_err(|e| format!("read on a read-only mount: {e}"))?;
    want(kept == b"KEPT", format!("a remount left {kept:?}"))?;

    ok("remount read-write", scratch.remount(0, "size=128k"))?;
    ok("create after the remount", create(&scratch.path("g")))?;
    let (_, options) = info(&at)?.options()?;
    want(options.contains("size=128k"), format!("super options after a remount are {options}"))?;

    // With MS_BIND, only this mount's flags change: its filesystem stays writable elsewhere.
    let again = point(&dir, "again")?;
    ok("bind", mount(&at, &again, "", MS_BIND, ""))?;
    let bound = Mounted(again);
    ok("make the bind read-only", bound.remount(MS_BIND | MS_RDONLY, ""))?;
    refused("create through the read-only bind", create(&bound.path("h")), EROFS)?;
    ok("create through the first mount", create(&scratch.path("h")))?;
    ok("see it through the bind", try_open(&bound.path("h"), O_RDONLY))?;
    refused("remount of what is no mount", mount("", &dir.path, "", MS_REMOUNT, ""), EINVAL)?;
    bound.unmount()?;
    scratch.unmount().map_err(CaseError::from)
}

/// mount(2), "Creating a bind mount" and "Moving a mount".
pub(super) fn bind_and_move() -> CaseResult {
    let dir = Dir::new("mount-bind", 0o755, 0, 0)?;
    let (from, to, moved) = (point(&dir, "from")?, point(&dir, "to")?, point(&dir, "moved")?);
    let scratch = Mounted::tmpfs(from, 0, "")?;
    let below = scratch.path("below");
    ok("mkdir", mkdir(&below, 0o755))?;
    make_file(&format!("{below}/f"), b"one file")?;

    ok("bind a directory", mount(&below, &to, "", MS_BIND, ""))?;
    let bound = Mounted(to);
    let (first, second) = (stat(&format!("{below}/f"))?, stat(&bound.path("f"))?);
    want(
        (first.st_dev, first.st_ino) == (second.st_dev, second.st_ino),
        "the bind shows a different file",
    )?;
    make_file(&bound.path("g"), b"made through the bind")?;
    ok("the other name of it", try_open(&format!("{below}/g"), O_RDONLY))?;
    refused("rmdir of a mount point", rmdir(&bound.0), EBUSY)?;

    let held = ok("hold a file open", open(&bound.path("f"), O_RDONLY | O_CLOEXEC, 0))?;
    let old = bound.0.clone();
    let bound = bound.move_to(moved)?;
    want(std::fs::read_dir(&old).map_err(|e| e.to_string())?.next().is_none(), "the old mount point still shows files")?;
    ok("a file at the new mount point", try_open(&bound.path("f"), O_RDONLY))?;
    let name = readlink(&format!("/proc/self/fd/{held}"));
    want(name.as_ref() == Ok(&bound.path("f")), format!("an open file's name after the move is {name:?}"))?;
    refused("umount with a file open", umount(&bound.0, 0), EBUSY)?;
    close(held);
    refused("move of what is no mount", mount(&old, &below, "", MS_MOVE, ""), EINVAL)?;

    bound.unmount()?;
    ok("the source after the umount", try_open(&format!("{below}/g"), O_RDONLY))?;
    running_program(&scratch, &old)?;
    scratch.unmount().map_err(CaseError::from)
}

/// umount(2), EBUSY, and proc_pid_exe(5): a program started through a
/// read-only bind of the writable `scratch` at `to`.
fn running_program(scratch: &Mounted, to: &str) -> Checked {
    let image = std::fs::read("/bin/sleep").map_err(|e| format!("reading /bin/sleep: {e}"))?;
    make_file(&scratch.path("sleep"), &image)?;
    ok("chmod", super::chmod(&scratch.path("sleep"), 0o755))?;

    for detached in [false, true] {
        ok("bind", mount(&scratch.0, to, "", MS_BIND, ""))?;
        let bound = Mounted(to.into());
        ok("make the bind read-only", bound.remount(MS_BIND | MS_RDONLY, ""))?;
        let path = bound.path("sleep");
        let mut child =
            std::process::Command::new(&path).arg("60").spawn().map_err(|e| format!("start {path}: {e}"))?;
        let link = format!("/proc/{}/exe", child.id());
        let checks = (|| -> Checked {
            match detached {
                false => refused("umount with a program running", umount(to, 0), EBUSY)?,
                true => ok("detach with a program running", umount(to, MNT_DETACH)).map(|_| ())?,
            }
            let flags = fstatvfs_flags(&link, O_RDONLY)?;
            want(flags & ST_RDONLY != 0, format!("detached {detached}: {link} opened with flags {flags:#x}"))
        })();
        let _ = child.kill();
        let _ = child.wait();
        checks?;
        if !detached {
            bound.unmount()?;
        }
    }
    Ok(())
}

/// One line of /proc/self/mountinfo. Its words follow proc_pid_mountinfo(5)'s
/// order: ID, parent, device, root, mount point, and options; no optional
/// fields; the separator; and type, source, and super options.
struct Line {
    text: String,
    words: Vec<String>,
}

impl Line {
    /// Word `number`, counted from 1.
    fn word(&self, number: usize) -> &str {
        self.words.get(number - 1).map_or("", String::as_str)
    }

    /// The per-mount and the per-superblock options.
    fn options(&self) -> Result<(String, String), String> {
        want(self.words.len() == 10 && self.word(7) == "-", format!("mountinfo line {}", self.text))?;
        Ok((self.word(6).into(), self.word(10).into()))
    }
}

/// The mountinfo line whose mount point, still escaped, is `at`.
fn info(at: &str) -> Result<Line, String> {
    let text = std::fs::read_to_string("/proc/self/mountinfo").map_err(|e| format!("mountinfo: {e}"))?;
    let mut lines = text.lines().filter(|line| line.split(' ').nth(4) == Some(at));
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return Err(format!("mountinfo has not one line for {at}:\n{text}"));
    };
    Ok(Line { text: line.into(), words: line.split(' ').map(String::from).collect() })
}

/// makedev(3)'s major and minor, as mountinfo prints them.
fn device(path: &str) -> Result<String, String> {
    let dev = stat(path)?.st_dev as u64;
    let major = dev >> 8 & 0xfff | dev >> 32 & 0xffff_f000;
    Ok(format!("{major}:{}", dev & 0xff | dev >> 12 & 0xffff_ff00))
}

/// proc_pid_mountinfo(5) for a tmpfs, a bind of a directory on it, and both
/// after a remount and a move.
pub(super) fn mountinfo() -> CaseResult {
    let dir = Dir::new("mount-info", 0o755, 0, 0)?;
    let at = point(&dir, "a b")?;
    let shown = dir.path("a\\040b");
    let scratch = Mounted::tmpfs(at.clone(), MS_NOSUID | MS_NODEV, "size=64k,mode=750")?;
    ok("mkdir", mkdir(&scratch.path("below"), 0o755))?;

    let first = info(&shown)?;
    let (options, super_options) = first.options()?;
    let set: Vec<&str> = options.split(',').collect();
    want(
        ["rw", "nosuid", "nodev"].iter().all(|word| set.contains(word)) && !set.contains(&"noexec"),
        format!("per-mount options {options}"),
    )?;
    want(
        super_options.split(',').next() == Some("rw")
            && super_options.contains("size=64k")
            && super_options.contains("mode=750"),
        format!("super options {super_options}"),
    )?;
    want(
        (first.word(4), first.word(8), first.word(9)) == ("/", "tmpfs", "scratch"),
        format!("root, type, or source in {}", first.text),
    )?;
    want(first.word(3) == device(&at)?, format!("device in {}, but st_dev is {}", first.text, device(&at)?))?;

    let bound = Mounted(point(&dir, "bound")?);
    ok("bind", mount(&scratch.path("below"), &bound.0, "", MS_BIND, ""))?;
    let second = info(&bound.0)?;
    want(
        second.word(4) == "/below" && second.word(8) == "tmpfs" && second.word(3) == first.word(3),
        format!("the bind's line {}", second.text),
    )?;
    want(
        second.word(1) != first.word(1) && second.word(2) == first.word(2),
        format!("mount and parent IDs in {} and {}", first.text, second.text),
    )?;
    // proc_pid_fdinfo(5): what is held by its path alone is on the mount that the path took.
    ok("mknod", mknod(&scratch.path("below/pipe"), S_IFIFO | 0o600, 0))?;
    for (path, line) in [(scratch.path("below/pipe"), &first), (bound.path("pipe"), &second)] {
        let fd = ok("open by its path alone", open(&path, O_PATH | O_CLOEXEC, 0))?;
        let held = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}"));
        close(fd);
        let held = held.map_err(|e| format!("fdinfo: {e}"))?;
        want(held.contains(&format!("mnt_id:\t{}\n", line.word(1))), format!("{held} of {path} on {}", line.text))?;
    }

    ok("remount", scratch.remount(MS_BIND | MS_RDONLY | MS_NOEXEC, ""))?;
    let (options, super_options) = info(&shown)?.options()?;
    let set: Vec<&str> = options.split(',').collect();
    want(
        set.contains(&"ro") && set.contains(&"noexec") && !set.contains(&"nosuid") && super_options.starts_with("rw"),
        format!("after a remount of the mount alone, {options} and {super_options}"),
    )?;

    let old = bound.0.clone();
    let bound = bound.move_to(point(&dir, "moved")?)?;
    let moved = info(&bound.0)?;
    want(moved.word(1) == second.word(1), format!("a move changed the mount ID: {}", moved.text))?;
    want(info(&old).is_err(), "mountinfo still has the old mount point")?;
    bound.unmount()?;

    // proc_pid_mountinfo(5) is not guarded, unlike the maps and the environment.
    let path = format!("/proc/{}/mountinfo", pid());
    as_user(A, || ok("a user's read of it", try_open(&path, O_RDONLY)).map(|_| ()))?;
    scratch.unmount().map_err(CaseError::from)
}

/// tmpfs(5): size=, nr_inodes=, and mode=.
pub(super) fn tmpfs_options() -> CaseResult {
    let dir = Dir::new("mount-tmpfs", 0o755, 0, 0)?;
    let at = point(&dir, "m")?;
    for bad in ["size=x", "mode=9", "no-such-option"] {
        refused(bad, mount("none", &at, "tmpfs", 0, bad), EINVAL)?;
    }

    let scratch = Mounted::tmpfs(at.clone(), 0, "size=64k,mode=1770,nr_inodes=4")?;
    let mode = stat(&at)?.st_mode & 0o7777;
    want(mode == 0o1770, format!("the root's mode is {mode:o}"))?;
    let file = scratch.path("f");
    let fd = ok("create", open(&file, O_CREAT | O_RDWR | O_CLOEXEC, 0o600))?;
    let block = [0x5au8; 4096];
    let written = (0..17).map(|_| write_fd(fd, &block)).take_while(|n| *n == 4096).count();
    let full = write_fd(fd, &block);
    close(fd);
    want(written == 16, format!("{written} pages fit in size=64k"))?;
    refused("a write to a full tmpfs", full, ENOSPC)?;

    // The root and f are two of the four inodes.
    ok("a third inode", create(&scratch.path("g")))?;
    ok("a fourth inode", create(&scratch.path("h")))?;
    refused("a fifth inode", create(&scratch.path("i")), ENOSPC)?;
    refused("an existing name", mkdir(&scratch.path("h"), 0o755), EEXIST)?;

    ok("unlink", unlink(&file))?;
    make_file(&file, &[1; 65536])?;
    let kept = std::fs::read(&file).map_err(|e| format!("read: {e}"))?;
    want(kept == [1; 65536], "a file that fills the tmpfs reads back changed")?;
    scratch.unmount()?;
    want(stat(&at)?.st_mode & 0o7777 == 0o755, "the mount point did not come back")?;
    Ok(())
}
