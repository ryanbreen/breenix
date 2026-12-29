//! Ruling DEV-640 lane 2, through the installed syscall ABI: FIFREEZE and
//! FITHAW (fsfreeze(8); ioctl numbers `_IOWR('X', 119, int)` and
//! `_IOWR('X', 120, int)` from the published header) on the BreenFS scratch
//! volume, and not on /, and POSIX ACLs (acl(5)) in system.posix_acl_access
//! and system.posix_acl_default on that volume, in the layout the published
//! header gives. tmpfs and ext2 do not freeze, and tmpfs keeps no ACL:
//! EOPNOTSUPP. The ACL cases use
//! the scratch volume so the test root carries no ACL. Errno numbers
//! are the rust-lang libc crate's Linux values.
use super::archive_metadata::USER;
use super::filesystem_write::on_scratch;
use super::{check, io, CaseResult};
use libbreenix::fs as sysfs;
use libbreenix::process;
use libbreenix::syscall::{nr, raw};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::time::Duration;

const EPERM: i64 = 1;
const EACCES: i64 = 13;
const EBUSY: i64 = 16;
const EINVAL: i64 = 22;
const ENODATA: i64 = 61;
const EOPNOTSUPP: i64 = 95;

/// ioctl_fsfreeze numbers: FIFREEZE and FITHAW.
const FIFREEZE: u64 = 0xC004_5877;
const FITHAW: u64 = 0xC004_5878;
/// wait4(2) WNOHANG; access(2) R_OK and W_OK; AT_FDCWD.
const WNOHANG: u64 = 1;
const R_OK: u64 = 4;
const W_OK: u64 = 2;
const AT_FDCWD: i64 = -100;

/// acl(5) tags and the xattr value's version and undefined id.
const VERSION: u32 = 2;
const USER_OBJ: u16 = 0x01;
const NAMED_USER: u16 = 0x02;
const GROUP_OBJ: u16 = 0x04;
const MASK: u16 = 0x10;
const OTHER: u16 = 0x20;
const UNDEFINED: u32 = u32::MAX;
const ACCESS: &str = "system.posix_acl_access";
const DEFAULT: &str = "system.posix_acl_default";

fn ioctl(fd: i32, request: u64) -> i64 {
    let mut unused = 0i32;
    unsafe { raw::syscall3(nr::IOCTL, fd as u64, request, &mut unused as *mut i32 as u64) as i64 }
}

fn refused(what: &str, ret: i64, errno: i64) -> CaseResult {
    check(ret == -errno, &format!("{what}: expected errno {errno}, got {ret}"))
}

fn ok(what: &str, ret: i64) -> CaseResult {
    check(ret >= 0, &format!("{what}: errno {}", -ret))
}

fn c(text: &str) -> Result<CString, String> {
    CString::new(text).map_err(|_| format!("{text:?} holds a NUL"))
}

fn setxattr(path: &str, name: &str, value: &[u8], follow: bool) -> Result<i64, String> {
    let (path, name) = (c(path)?, c(name)?);
    let call = if follow { nr::SETXATTR } else { nr::LSETXATTR };
    Ok(unsafe {
        raw::syscall5(call, path.as_ptr() as u64, name.as_ptr() as u64, value.as_ptr() as u64, value.len() as u64, 0)
    } as i64)
}

fn getxattr(path: &str, name: &str) -> Result<Result<Vec<u8>, i64>, String> {
    let (path, name) = (c(path)?, c(name)?);
    let mut bytes = [0u8; 256];
    let ret = unsafe {
        raw::syscall4(nr::GETXATTR, path.as_ptr() as u64, name.as_ptr() as u64, bytes.as_mut_ptr() as u64, bytes.len() as u64)
    } as i64;
    Ok(if ret < 0 { Err(-ret) } else { Ok(bytes[..ret as usize].to_vec()) })
}

fn access(path: &str, mode: u64) -> Result<i64, String> {
    let path = c(path)?;
    Ok(unsafe { raw::syscall3(nr::FACCESSAT, AT_FDCWD as u64, path.as_ptr() as u64, mode) } as i64)
}

/// An ACL xattr value: the version, then (tag, perm, id) entries.
fn acl(entries: &[(u16, u16, u32)]) -> Vec<u8> {
    let mut bytes = VERSION.to_le_bytes().to_vec();
    for &(tag, perm, id) in entries {
        bytes.extend_from_slice(&tag.to_le_bytes());
        bytes.extend_from_slice(&perm.to_le_bytes());
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    bytes
}

fn mode(path: &str) -> Result<u32, String> {
    Ok(io(fs::symlink_metadata(path))?.mode() & 0o7777)
}

fn chmod(path: &str, bits: u32) -> CaseResult {
    Ok(io(fs::set_permissions(path, Permissions::from_mode(bits)))?)
}

fn errno_of<T>(result: std::io::Result<T>) -> i64 {
    match result {
        Ok(_) => 0,
        Err(error) => -i64::from(error.raw_os_error().unwrap_or(-1)),
    }
}

fn text(path: &Path) -> Result<String, String> {
    path.to_str().map(str::to_string).ok_or_else(|| "scratch path is not UTF-8".to_string())
}

/// Thaws the filesystem `fd` names when dropped, so a failed case leaves
/// the scratch volume writable for its unmount.
struct Frozen(i32);

impl Drop for Frozen {
    fn drop(&mut self) {
        let _ = ioctl(self.0, FITHAW);
    }
}

/// fsfreeze(8) on the scratch volume: root only; a second freeze is EBUSY;
/// a writer waits until the thaw; thawing an unfrozen volume is EINVAL.
pub(super) fn fsfreeze() -> CaseResult {
    on_scratch(|scratch| {
        let work = text(&scratch.work)?;
        let dir = io(File::open(&work))?;
        let fd = dir.as_raw_fd();
        as_user(|| refused("FIFREEZE by a user", ioctl(fd, FIFREEZE), EPERM))?;
        refused("FITHAW of a thawed volume", ioctl(fd, FITHAW), EINVAL)?;
        // A write(2) to a file opened before the freeze: the data write
        // waits at the gate, not only a create.
        let held = format!("{work}/held");
        let mut writer = io(OpenOptions::new().create(true).append(true).open(&held))?;
        ok("FIFREEZE", ioctl(fd, FIFREEZE))?;
        let frozen = Frozen(fd);
        refused("a second FIFREEZE", ioctl(fd, FIFREEZE), EBUSY)?;
        // The writer says it is about to write, so the wait below starts once
        // its write has begun rather than before it runs.
        let (ready, starting) = libbreenix::io::pipe()?;
        let child = match process::fork()? {
            process::ForkResult::Child => {
                let _ = libbreenix::io::write(starting, b"w");
                let wrote = writer.write_all(b"after the thaw").is_ok();
                process::exit(if wrote { 0 } else { 1 })
            }
            process::ForkResult::Parent(pid) => pid.raw() as i32,
        };
        drop(writer);
        let _ = libbreenix::io::close(starting);
        let mut byte = [0u8; 1];
        let started = libbreenix::io::read(ready, &mut byte);
        let _ = libbreenix::io::close(ready);
        check(matches!(started, Ok(1)), &format!("the writer did not start ({started:?})"))?;
        std::thread::sleep(Duration::from_millis(300));
        let mut status = 0i32;
        let early = unsafe { raw::syscall4(nr::WAIT4, child as u64, &mut status as *mut i32 as u64, WNOHANG, 0) } as i64;
        let size = io(fs::metadata(&held))?.len();
        ok("FITHAW", ioctl(fd, FITHAW))?;
        core::mem::forget(frozen);
        let mut status = 0i32;
        process::waitpid(child, &mut status, 0)?;
        check(early == 0, &format!("the writer finished while the volume was frozen (wait4 {early})"))?;
        check(size == 0, &format!("{size} bytes landed while the volume was frozen"))?;
        check(status == 0, &format!("the held writer failed after the thaw (status {status})"))?;
        check(io(fs::read(&held))? == b"after the thaw", "the held write landed")?;
        refused("a second FITHAW", ioctl(fd, FITHAW), EINVAL)
    })
}

/// Run `test` in a child as the suite's unprivileged user (`USER`), with
/// that group too and no supplementary groups, so neither the root-owned
/// file's owner class nor its group class applies to it.
fn as_user(test: impl FnOnce() -> CaseResult) -> CaseResult {
    match process::fork()? {
        process::ForkResult::Child => {
            let result = (|| -> CaseResult {
                let groups = unsafe { raw::syscall2(nr::SETGROUPS, 0, 0) } as i64;
                check(groups == 0, &format!("setgroups: {groups}"))?;
                let gid = unsafe { raw::syscall3(nr::SETRESGID, USER, USER, USER) } as i64;
                check(gid == 0, &format!("setresgid: {gid}"))?;
                let uid = unsafe { raw::syscall1(nr::SETUID, USER) } as i64;
                check(uid == 0, &format!("setuid: {uid}"))?;
                test()
            })();
            if let Err(e) = result {
                eprintln!("non-root ACL check failed {e:?}");
                process::exit(1);
            }
            process::exit(0)
        }
        process::ForkResult::Parent(pid) => {
            let mut status = 0;
            process::waitpid(pid.raw() as i32, &mut status, 0)?;
            check(status == 0, &format!("non-root child status {status}"))
        }
    }
}

/// A tmpfs of this case's own, removed when dropped.
struct Tmpfs(String);

impl Drop for Tmpfs {
    fn drop(&mut self) {
        let _ = sysfs::umount2(&self.0, 0);
        let _ = fs::remove_dir(&self.0);
    }
}

/// tmpfs and ext2 do not freeze, and tmpfs keeps no POSIX ACLs: EOPNOTSUPP (the
/// documented stubs). ext2 shows the ACLs of its disk, and says ENODATA of a
/// file without one, as Linux does. The ext2 mount is the one a BreenFS-root
/// boot carries.
pub(super) fn unsupported() -> CaseResult {
    let at = format!("/tmp/fsfreeze-tmpfs-{}", std::process::id());
    io(fs::create_dir(&at))?;
    let tmpfs = Tmpfs(at.clone());
    unsafe { sysfs::mount("scratch", &at, "tmpfs", 0, std::ptr::null()) }.map_err(|e| e.to_string())?;
    let file = format!("{at}/file");
    io(fs::write(&file, b"t"))?;
    let mounts = io(fs::read_to_string("/proc/mounts"))?;
    let ext2 = mounts.lines().map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|row| row.len() == 6 && row[2] == "ext2").map(|row| row[1].to_string())
        .ok_or("no ext2 mount in this boot")?;
    let minimal = acl(&[(USER_OBJ, 6, UNDEFINED), (GROUP_OBJ, 4, UNDEFINED), (OTHER, 4, UNDEFINED)]);
    for (name, path, none) in [("tmpfs", at.as_str(), EOPNOTSUPP), ("ext2", ext2.as_str(), ENODATA)] {
        let dir = io(File::open(path))?;
        refused(&format!("FIFREEZE on {name}"), ioctl(dir.as_raw_fd(), FIFREEZE), EOPNOTSUPP)?;
        refused(&format!("FITHAW on {name}"), ioctl(dir.as_raw_fd(), FITHAW), EOPNOTSUPP)?;
        refused(&format!("getxattr {ACCESS} on {name}"), getxattr(path, ACCESS)?.err().map_or(0, |e| -e), none)?;
    }
    refused("setxattr of an access ACL on tmpfs", setxattr(&file, ACCESS, &minimal, true)?, EOPNOTSUPP)?;
    refused("setxattr of a default ACL on tmpfs", setxattr(&at, DEFAULT, &minimal, true)?, EOPNOTSUPP)?;
    drop(tmpfs);
    Ok(())
}

/// acl(5) on BreenFS: a named-user entry grants what the mode does not,
/// limited by the mask, which chmod(2) sets; only the owner or root sets
/// an ACL; a directory's entries decide search and entry edits; a minimal
/// ACL leaves only the mode.
pub(super) fn acl_access() -> CaseResult {
    on_scratch(|scratch| {
        let work = text(&scratch.work)?;
        chmod(&work, 0o755)?;
        let file = format!("{work}/shared");
        io(fs::write(&file, b"secret"))?;
        chmod(&file, 0o640)?;
        as_user(|| check(errno_of(File::open(&file)) == -EACCES, "the mode alone refuses another user"))?;

        let entries = acl(&[(USER_OBJ, 6, UNDEFINED), (NAMED_USER, 4, USER as u32), (GROUP_OBJ, 4, UNDEFINED),
            (MASK, 4, UNDEFINED), (OTHER, 0, UNDEFINED)]);
        ok("setxattr of an access ACL", setxattr(&file, ACCESS, &entries, true)?)?;
        check(mode(&file)? == 0o640, "the mask is the group class")?;
        check(getxattr(&file, ACCESS)? == Ok(entries.clone()), "getxattr returns the ACL")?;
        as_user(|| {
            let mut read = String::new();
            io(io(File::open(&file))?.read_to_string(&mut read))?;
            check(read == "secret", "the named user reads")?;
            check(errno_of(OpenOptions::new().write(true).open(&file)) == -EACCES, "the named user may not write")?;
            check(access(&file, R_OK)? == 0 && access(&file, W_OK)? == -EACCES, "access(2) follows the ACL")?;
            refused("setxattr of an ACL by a user who is not the owner", setxattr(&file, ACCESS, &entries, true)?, EPERM)
        })?;

        // chmod(2) sets the mask: group bits 0 deny the named user.
        chmod(&file, 0o600)?;
        let masked = acl(&[(USER_OBJ, 6, UNDEFINED), (NAMED_USER, 4, USER as u32), (GROUP_OBJ, 4, UNDEFINED),
            (MASK, 0, UNDEFINED), (OTHER, 0, UNDEFINED)]);
        check(getxattr(&file, ACCESS)? == Ok(masked), "chmod sets the mask entry")?;
        as_user(|| check(errno_of(File::open(&file)) == -EACCES, "a zero mask refuses the named user"))?;

        // A directory's ACL decides search and entry edits.
        let dir = format!("{work}/team");
        io(fs::create_dir(&dir))?;
        chmod(&dir, 0o700)?;
        let rwx = acl(&[(USER_OBJ, 7, UNDEFINED), (NAMED_USER, 7, USER as u32), (GROUP_OBJ, 0, UNDEFINED),
            (MASK, 7, UNDEFINED), (OTHER, 0, UNDEFINED)]);
        ok("setxattr of a directory's ACL", setxattr(&dir, ACCESS, &rwx, true)?)?;
        check(mode(&dir)? == 0o770, "the directory's mask is its group class")?;
        let inside = format!("{dir}/by-user");
        as_user(|| {
            io(io(File::create(&inside))?.write_all(b"u"))?;
            check(io(fs::metadata(&inside))?.uid() == USER as u32, "the named user created a file")?;
            io(fs::rename(&inside, format!("{dir}/renamed")))?;
            Ok(io(fs::remove_file(format!("{dir}/renamed")))?)
        })?;

        // A minimal ACL is the mode alone.
        let minimal = acl(&[(USER_OBJ, 6, UNDEFINED), (GROUP_OBJ, 4, UNDEFINED), (OTHER, 0, UNDEFINED)]);
        ok("setxattr of a minimal ACL", setxattr(&file, ACCESS, &minimal, true)?)?;
        check(mode(&file)? == 0o640, "a minimal ACL sets the mode")?;
        check(getxattr(&file, ACCESS)? == Err(ENODATA), "a minimal ACL leaves no attribute")
    })
}

/// acl(5) "OBJECT CREATION AND DEFAULT ACLs": a new file and directory
/// take the parent's default ACL, limited by the requested mode, and the
/// umask is not applied; a default ACL needs a directory, and a symlink
/// keeps no ACL.
pub(super) fn acl_default() -> CaseResult {
    on_scratch(|scratch| {
        let work = text(&scratch.work)?;
        chmod(&work, 0o755)?;
        let dir = format!("{work}/inherit");
        io(fs::create_dir(&dir))?;
        chmod(&dir, 0o755)?;
        let default = acl(&[(USER_OBJ, 7, UNDEFINED), (NAMED_USER, 6, USER as u32), (GROUP_OBJ, 5, UNDEFINED),
            (MASK, 7, UNDEFINED), (OTHER, 0, UNDEFINED)]);
        ok("setxattr of a default ACL", setxattr(&dir, DEFAULT, &default, true)?)?;
        check(mode(&dir)? == 0o755, "a default ACL leaves the directory's mode")?;

        let previous = unsafe { raw::syscall1(nr::UMASK, 0o022) };
        let file = format!("{dir}/notes");
        let sub = format!("{dir}/sub");
        let made = (|| -> CaseResult {
            io(OpenOptions::new().write(true).create_new(true).mode(0o666).open(&file))?;
            Ok(io(fs::DirBuilder::new().mode(0o777).create(&sub))?)
        })();
        unsafe { raw::syscall1(nr::UMASK, previous) };
        made?;
        check(mode(&file)? == 0o660, &format!("the file's mode comes from the ACL, not the umask: {:o}", mode(&file)?))?;
        let inherited = acl(&[(USER_OBJ, 6, UNDEFINED), (NAMED_USER, 6, USER as u32), (GROUP_OBJ, 5, UNDEFINED),
            (MASK, 6, UNDEFINED), (OTHER, 0, UNDEFINED)]);
        check(getxattr(&file, ACCESS)? == Ok(inherited), "the file inherits the default ACL")?;
        check(getxattr(&file, DEFAULT)? == Err(ENODATA), "a file has no default ACL")?;
        check(mode(&sub)? == 0o770, "the directory's mode comes from the ACL")?;
        check(getxattr(&sub, DEFAULT)? == Ok(default.clone()), "a directory inherits the default ACL")?;
        as_user(|| Ok(io(io(OpenOptions::new().write(true).open(&file))?.write_all(b"from the named user"))?))?;

        refused("a default ACL on a file", setxattr(&file, DEFAULT, &default, true)?, EINVAL)?;
        let link = format!("{dir}/link");
        io(symlink("notes", &link))?;
        refused("an ACL on a symlink", setxattr(&link, ACCESS, &default, false)?, EOPNOTSUPP)
    })
}
