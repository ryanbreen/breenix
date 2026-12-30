//! The storage and file interfaces of ruling DEV-618 lane (b), through the
//! installed syscall ABI on the test root: inode flags (ioctl_iflags(2)),
//! FIEMAP and FIBMAP (ioctl_fiemap(2)), FITRIM and BLKDISCARD (fstrim(8) and
//! blkdiscard(8)), BLKPG (ioctl_list(2), partx(8)), and RENAME_EXCHANGE
//! (rename(2)). Errno numbers are the rust-lang libc crate's Linux values.
use super::archive_metadata::{as_user, USER};
use super::{check, io, CacheFile, CaseResult};
use libbreenix::syscall::{nr, raw};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};

const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const ENXIO: i64 = 6;
const EBADF: i64 = 9;
const EACCES: i64 = 13;
const EBUSY: i64 = 16;
const EINVAL: i64 = 22;
const EBADR: i64 = 53;
const EOPNOTSUPP: i64 = 95;

/// ioctl_iflags(2) requests and flags, as the libc crate binds them.
const FS_IOC_GETFLAGS: u64 = 0x8008_6601;
const FS_IOC_SETFLAGS: u64 = 0x4008_6602;
const FS_IOC32_GETFLAGS: u64 = 0x8004_6601;
const IMMUTABLE: i32 = 0x10;
const APPEND: i32 = 0x20;
const NODUMP: i32 = 0x40;
/// FS_SECRM_FL, which no filesystem here keeps.
const SECRM: i32 = 0x1;

/// ioctl_fiemap(2): FS_IOC_FIEMAP is `_IOWR('f', 11, struct fiemap)`.
const FS_IOC_FIEMAP: u64 = 0xC020_660B;
const FIBMAP: u64 = 1;
const FIEMAP_FLAG_SYNC: u32 = 1;
const FIEMAP_FLAG_XATTR: u32 = 2;
const FIEMAP_EXTENT_LAST: u32 = 1;
const FIEMAP_EXTENT_UNKNOWN: u32 = 2;
const FIEMAP_EXTENT_DELALLOC: u32 = 4;

/// fstrim(8)'s FITRIM, `_IOWR('X', 121, struct fstrim_range)`, and
/// blkdiscard(8)'s BLKDISCARD; ioctl_list(2)'s BLKPG, BLKSSZGET and BLKGETSIZE64.
const FITRIM: u64 = 0xC018_5879;
const BLKDISCARD: u64 = 0x1277;
const BLKPG: u64 = 0x1269;
const BLKSSZGET: u64 = 0x1268;
const BLKGETSIZE64: u64 = 0x8008_1272;
pub(super) const BLKPG_ADD_PARTITION: i32 = 1;
pub(super) const BLKPG_DEL_PARTITION: i32 = 2;
pub(super) const BLKPG_RESIZE_PARTITION: i32 = 3;

/// rename(2): RENAME_NOREPLACE and RENAME_EXCHANGE, and AT_FDCWD.
const RENAME_NOREPLACE: u64 = 1;
const RENAME_EXCHANGE: u64 = 2;
const AT_FDCWD: i64 = -100;

/// BreenFS format::BLOCK_SIZE, the unit FIBMAP counts in.
const BLOCK: u64 = 4096;

pub(super) fn ioctl(fd: i32, request: u64, arg: u64) -> i64 {
    unsafe { raw::syscall3(nr::IOCTL, fd as u64, request, arg) as i64 }
}

fn ok(what: &str, ret: i64) -> Result<i64, String> {
    if ret < 0 { Err(format!("{what}: errno {}", -ret)) } else { Ok(ret) }
}

fn refused(what: &str, ret: i64, errno: i64) -> CaseResult {
    check(ret == -errno, &format!("{what}: expected errno {errno}, got {ret}"))
}

fn open(path: &str, flags: i32) -> Result<File, i64> {
    let mut options = OpenOptions::new();
    let access = flags & 3;
    options.read(access != 1).write(access != 0).custom_flags(flags & !3);
    options.open(path).map_err(|e| e.raw_os_error().map_or(-1, |errno| -i64::from(errno)))
}

fn open_errno(path: &str, flags: i32) -> i64 {
    open(path, flags).map_or_else(|errno| errno, |_| 0)
}

fn flags(fd: i32) -> Result<i32, String> {
    let mut value = 0i32;
    ok("FS_IOC_GETFLAGS", ioctl(fd, FS_IOC_GETFLAGS, &mut value as *mut i32 as u64))?;
    Ok(value)
}

fn set_flags(fd: i32, value: i32) -> i64 {
    ioctl(fd, FS_IOC_SETFLAGS, &value as *const i32 as u64)
}

/// Clears a descriptor's flags when the case ends, so its files can go.
struct Flagged<'a>(&'a File);

impl Drop for Flagged<'_> {
    fn drop(&mut self) {
        set_flags(self.0.as_raw_fd(), 0);
    }
}

fn renameat2(from: &str, to: &str, flags: u64) -> i64 {
    let (Ok(from), Ok(to)) = (CString::new(from), CString::new(to)) else { return -EINVAL };
    unsafe {
        raw::syscall5(nr::RENAMEAT2, AT_FDCWD as u64, from.as_ptr() as u64, AT_FDCWD as u64, to.as_ptr() as u64, flags)
            as i64
    }
}

fn io_errno(result: std::io::Result<()>) -> i64 {
    result.map_or_else(|e| e.raw_os_error().map_or(-1, |errno| -i64::from(errno)), |()| 0)
}

/// utimensat(2) on a descriptor: now when `times` is not given.
fn touch(fd: i32, times: Option<[[i64; 2]; 2]>) -> i64 {
    // The libc crate's Linux SYS_utimensat.
    #[cfg(target_arch = "x86_64")]
    const UTIMENSAT: u64 = 280;
    #[cfg(target_arch = "aarch64")]
    const UTIMENSAT: u64 = 88;
    let pointer = times.as_ref().map_or(0, |times| times.as_ptr() as u64);
    unsafe { raw::syscall4(UTIMENSAT, fd as u64, 0, pointer, 0) as i64 }
}

fn fchmod(fd: i32, mode: u64) -> i64 {
    unsafe { raw::syscall2(nr::FCHMOD, fd as u64, mode) as i64 }
}

fn fchown(fd: i32, owner: u64) -> i64 {
    unsafe { raw::syscall3(nr::FCHOWN, fd as u64, owner, owner) as i64 }
}

fn ftruncate(fd: i32, length: u64) -> i64 {
    unsafe { raw::syscall2(nr::FTRUNCATE, fd as u64, length) as i64 }
}

fn fallocate(fd: i32, mode: u64, offset: u64, length: u64) -> i64 {
    unsafe { raw::syscall4(nr::FALLOCATE, fd as u64, mode, offset, length) as i64 }
}

fn fsetxattr(fd: i32) -> i64 {
    let (name, value) = (b"user.flagged\0", b"v");
    unsafe { raw::syscall5(nr::FSETXATTR, fd as u64, name.as_ptr() as u64, value.as_ptr() as u64, 1, 0) as i64 }
}

fn created(file: &CacheFile, contents: &[u8]) -> Result<File, String> {
    fs::write(&file.0, contents).map_err(|e| format!("create {:?}: {e}", file.0))?;
    OpenOptions::new().read(true).write(true).open(&file.0).map_err(|e| format!("open {:?}: {e}", file.0))
}

fn path(file: &CacheFile) -> Result<&str, String> {
    file.0.to_str().ok_or_else(|| "bad fixture path".to_string())
}

/// A scratch directory, removed with what is left in it.
struct Scratch(String);

impl Scratch {
    fn new(name: &str) -> Result<Self, String> {
        let dir = format!("/tmp/{name}-{}", std::process::id());
        fs::create_dir(&dir).map_err(|e| format!("mkdir {dir}: {e}"))?;
        Ok(Self(dir))
    }

    fn at(&self, name: &str) -> String {
        format!("{}/{name}", self.0)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The edits an immutable file and directory refuse, root's included.
pub(super) fn immutable() -> CaseResult {
    let file = CacheFile::new("immutable");
    let name = path(&file)?;
    let fd = created(&file, b"abc")?;
    let raw_fd = fd.as_raw_fd();
    check(flags(raw_fd)? == 0, "a new file has flags")?;
    refused("an unsupported flag", set_flags(raw_fd, IMMUTABLE | SECRM), EOPNOTSUPP)?;
    ok("set IMMUTABLE", set_flags(raw_fd, IMMUTABLE))?;
    let _flagged = Flagged(&fd);
    let mut narrow = 0i32;
    ok("FS_IOC32_GETFLAGS", ioctl(raw_fd, FS_IOC32_GETFLAGS, &mut narrow as *mut i32 as u64))?;
    check(flags(raw_fd)? == IMMUTABLE && narrow == IMMUTABLE, "flags read back")?;
    for (what, mode) in [("write", 1), ("read-write", 2), ("truncate", 0o1000), ("append", 0o2001)] {
        refused(&format!("{what} open"), open_errno(name, mode), EPERM)?;
    }
    check(open(name, 0).is_ok(), "an open for reading")?;
    // `fd` was opened for reading and writing before the flag was set.
    refused("write through the open descriptor", io_errno((&fd).write_all(b"X")), EPERM)?;
    refused("pwrite through the open descriptor", io_errno(fd.write_at(b"X", 0).map(drop)), EPERM)?;
    refused("chmod", fchmod(raw_fd, 0o600), EPERM)?;
    refused("chown", fchown(raw_fd, 0), EPERM)?;
    refused("ftruncate", ftruncate(raw_fd, 0), EPERM)?;
    refused("fallocate", fallocate(raw_fd, 0, 0, BLOCK), EPERM)?;
    refused("setxattr", fsetxattr(raw_fd), EPERM)?;
    // utimensat(2): EACCES for the current time, EPERM for given times.
    refused("utimensat now", touch(raw_fd, None), EACCES)?;
    const UTIME_NOW: i64 = (1 << 30) - 1;
    refused("utimensat with UTIME_NOW", touch(raw_fd, Some([[0, UTIME_NOW], [0, UTIME_NOW]])), EACCES)?;
    refused("utimensat to given times", touch(raw_fd, Some([[1, 0], [1, 0]])), EPERM)?;
    refused("unlink", io_errno(fs::remove_file(name)), EPERM)?;
    refused("rename", io_errno(fs::rename(name, format!("{name}-moved"))), EPERM)?;
    refused("link", io_errno(fs::hard_link(name, format!("{name}-link"))), EPERM)?;
    check(io(fs::read(name))? == b"abc", "contents changed")?;
    as_user(|| refused("a user clearing IMMUTABLE", set_flags(raw_fd, 0), EPERM))?;

    let dir = Scratch::new("iflags-immutable")?;
    let old = dir.at("old");
    io(fs::write(&old, b"x"))?;
    let dir_fd = io(File::open(&dir.0))?;
    ok("set IMMUTABLE on a directory", set_flags(dir_fd.as_raw_fd(), IMMUTABLE))?;
    let flagged_dir = Flagged(&dir_fd);
    refused("create in it", open_errno(&dir.at("new"), 0o101), EPERM)?;
    refused("mkdir in it", io_errno(fs::create_dir(dir.at("sub"))), EPERM)?;
    refused("unlink in it", io_errno(fs::remove_file(&old)), EPERM)?;
    refused("rename out of it", io_errno(fs::rename(&old, format!("{name}-out"))), EPERM)?;
    drop(flagged_dir);
    io(fs::remove_file(&old))?;

    // Root may clear the flag, and the file changes again.
    ok("clear IMMUTABLE", set_flags(raw_fd, 0))?;
    ok("ftruncate once cleared", ftruncate(raw_fd, 1))?;

    // The owner may change NODUMP, but not the flags that fix a file.
    let owned = CacheFile::new("iflags-owned");
    let owned_fd = created(&owned, b"")?;
    ok("chown to the user", fchown(owned_fd.as_raw_fd(), USER))?;
    as_user(|| {
        ok("the owner sets NODUMP", set_flags(owned_fd.as_raw_fd(), NODUMP))?;
        check(flags(owned_fd.as_raw_fd())? == NODUMP, "NODUMP read back")?;
        refused("the owner sets APPEND", set_flags(owned_fd.as_raw_fd(), NODUMP | APPEND), EPERM)
    })
}

/// An append-only file only grows, through descriptors opened with O_APPEND.
pub(super) fn append() -> CaseResult {
    const O_WRONLY: i32 = 1;
    const O_APPEND: i32 = 0o2000;
    const O_TRUNC: i32 = 0o1000;
    const O_NONBLOCK: i32 = 0o4000;
    const KEEP_SIZE: u64 = 1;
    const PUNCH_HOLE: u64 = 2;
    let file = CacheFile::new("append");
    let name = path(&file)?;
    let fd = created(&file, b"abc")?;
    ok("set APPEND", set_flags(fd.as_raw_fd(), APPEND))?;
    let _flagged = Flagged(&fd);
    refused("open for writing", open_errno(name, O_WRONLY), EPERM)?;
    refused("open for reading and writing", open_errno(name, 2), EPERM)?;
    refused("open with O_TRUNC", open_errno(name, O_WRONLY | O_APPEND | O_TRUNC), EPERM)?;
    // `fd` was opened for reading and writing, without O_APPEND, before the
    // flag was set: it may not rewrite the stored bytes either.
    refused("write through the open descriptor", io_errno((&fd).write_all(b"X")), EPERM)?;
    refused("pwrite through the open descriptor", io_errno(fd.write_at(b"X", 0).map(drop)), EPERM)?;
    let appender = open(name, O_WRONLY | O_APPEND).map_err(|errno| format!("open with O_APPEND: errno {}", -errno))?;
    let a = appender.as_raw_fd();
    io((&appender).write_all(b"de"))?;
    check(io(fs::read(name))? == b"abcde", "the append landed at the end")?;
    let setfl = |flags: i32| unsafe { raw::syscall3(nr::FCNTL, a as u64, 4, flags as u64) as i64 };
    refused("F_SETFL without O_APPEND", setfl(0), EPERM)?;
    ok("F_SETFL keeping O_APPEND", setfl(O_APPEND | O_NONBLOCK))?;
    refused("ftruncate", ftruncate(a, 0), EPERM)?;
    ok("fallocate with KEEP_SIZE", fallocate(a, KEEP_SIZE, 0, 2 * BLOCK))?;
    // fallocate(2): EPERM for FALLOC_FL_PUNCH_HOLE (2) on an append-only file.
    refused("fallocate punching a hole", fallocate(a, PUNCH_HOLE | KEEP_SIZE, 0, 2), EPERM)?;
    // A positional write would rewrite stored bytes, which append-only
    // forbids; Breenix refuses it (pwrite(2) on Linux appends instead).
    refused("pwrite over stored bytes", io_errno(appender.write_at(b"X", 0).map(drop)), EPERM)?;
    ok("utimensat now", touch(a, None))?;
    refused("utimensat to given times", touch(a, Some([[1, 0], [1, 0]])), EPERM)?;
    refused("chmod", fchmod(a, 0o600), EPERM)?;
    refused("unlink", io_errno(fs::remove_file(name)), EPERM)?;
    check(io(fs::read(name))? == b"abcde", "contents changed")?;

    // An append-only directory takes names and refuses a removal.
    let dir = Scratch::new("iflags-append")?;
    let dir_fd = io(File::open(&dir.0))?;
    ok("set APPEND on a directory", set_flags(dir_fd.as_raw_fd(), APPEND))?;
    let _flagged_dir = Flagged(&dir_fd);
    let child = dir.at("child");
    io(fs::write(&child, b"x"))?;
    refused("unlink in it", io_errno(fs::remove_file(&child)), EPERM)?;
    refused("rename out of it", io_errno(fs::rename(&child, format!("{name}-out"))), EPERM)
}

/// `struct fiemap` and eight `struct fiemap_extent`s (ioctl_fiemap(2)).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Extent {
    logical: u64,
    physical: u64,
    length: u64,
    reserved64: [u64; 2],
    flags: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Default)]
struct Map {
    start: u64,
    length: u64,
    flags: u32,
    mapped: u32,
    count: u32,
    reserved: u32,
    extents: [Extent; 8],
}

fn map(fd: i32, start: u64, length: u64, flags: u32, count: u32) -> (i64, Map) {
    let mut map = Map { start, length, flags, count, ..Map::default() };
    let ret = ioctl(fd, FS_IOC_FIEMAP, &mut map as *mut Map as u64);
    (ret, map)
}

fn fibmap(fd: i32, block: i32) -> Result<i32, i64> {
    let mut value = block;
    match ioctl(fd, FIBMAP, &mut value as *mut i32 as u64) {
        0 => Ok(value),
        ret => Err(ret),
    }
}

/// sync(2) twice. On a journalled BreenFS root an fsync logs a file's pages
/// in the journal, and they have device blocks only once a checkpoint lands;
/// the second sync lands a checkpoint the first left replaying.
fn checkpoint() {
    for _ in 0..2 {
        unsafe { raw::syscall0(nr::SYNC) };
    }
}

/// FIEMAP reports a file's stored runs and holes; FIBMAP its blocks, to root.
pub(super) fn fiemap() -> CaseResult {
    let file = CacheFile::new("fiemap");
    let fd = created(&file, b"")?;
    let raw_fd = fd.as_raw_fd();
    io(fd.write_all_at(&[b'a'; BLOCK as usize], 0))?;
    io(fd.write_all_at(&[b'b'; BLOCK as usize], 3 * BLOCK))?;
    io(fd.sync_all())?;
    checkpoint();
    let (ret, counted) = map(raw_fd, 0, u64::MAX, 0, 0);
    ok("FIEMAP count", ret)?;
    check(counted.mapped == 2, &format!("{} extents counted", counted.mapped))?;
    let (ret, whole) = map(raw_fd, 0, u64::MAX, 0, 8);
    ok("FIEMAP", ret)?;
    let [first, second] = [whole.extents[0], whole.extents[1]];
    check(whole.mapped == 2, &format!("{} extents mapped", whole.mapped))?;
    check(first.logical == 0 && first.length == BLOCK && first.flags == 0, "first extent")?;
    check(second.logical == 3 * BLOCK && second.length == BLOCK && second.flags == FIEMAP_EXTENT_LAST, "last extent")?;
    check(first.physical != 0 && first.physical % BLOCK == 0 && second.physical % BLOCK == 0, "device bytes")?;
    let (ret, inside) = map(raw_fd, BLOCK, 3 * BLOCK, 0, 8);
    ok("FIEMAP from a hole", ret)?;
    check(inside.mapped == 1 && inside.extents[0].logical == 3 * BLOCK, "a range from the hole")?;
    for asked in [FIEMAP_FLAG_XATTR, 0x80 | FIEMAP_FLAG_SYNC] {
        let (ret, refusal) = map(raw_fd, 0, u64::MAX, asked, 8);
        refused(&format!("FIEMAP flags {asked:#x}"), ret, EBADR)?;
        check(refusal.flags == asked & !FIEMAP_FLAG_SYNC, &format!("EBADR left flags {:#x}", refusal.flags))?;
    }
    // FIEMAP_FLAG_SYNC syncs the file before mapping it. A page the journal
    // holds has no device block yet: it is DELALLOC and UNKNOWN at physical
    // 0 until a checkpoint; a page a checkpoint wrote has its block.
    io(fd.write_all_at(&[b'c'; BLOCK as usize], 6 * BLOCK))?;
    let (ret, synced) = map(raw_fd, 0, u64::MAX, FIEMAP_FLAG_SYNC, 8);
    ok("FIEMAP with SYNC", ret)?;
    let last = synced.extents[2];
    let pending = FIEMAP_EXTENT_DELALLOC | FIEMAP_EXTENT_UNKNOWN;
    check(synced.mapped == 3 && last.logical == 6 * BLOCK && last.flags & FIEMAP_EXTENT_LAST != 0, "the synced page")?;
    let located = last.flags & pending == 0 && last.physical != 0;
    let journalled = last.flags & pending == pending && last.physical == 0;
    check(located || journalled, "synced flags agree with the location")?;
    checkpoint();
    let (ret, landed) = map(raw_fd, 6 * BLOCK, BLOCK, 0, 8);
    ok("FIEMAP after a checkpoint", ret)?;
    let last = landed.extents[0];
    check(landed.mapped == 1 && last.physical != 0 && last.flags == FIEMAP_EXTENT_LAST, "the checkpointed page")?;

    check(fibmap(raw_fd, 0) == Ok((first.physical / BLOCK) as i32), "FIBMAP of the first block")?;
    check(fibmap(raw_fd, 1) == Ok(0), "FIBMAP of a hole")?;
    check(fibmap(raw_fd, -1) == Err(-EINVAL), "FIBMAP of a negative block")?;
    as_user(|| {
        check(fibmap(raw_fd, 0) == Err(-EPERM), "a user's FIBMAP")?;
        ok("a user's FIEMAP", map(raw_fd, 0, u64::MAX, 0, 8).0)?;
        Ok(())
    })
}

/// No device here discards, so FITRIM is an honest EOPNOTSUPP to root, and
/// BLKDISCARD takes a node open for writing.
pub(super) fn fitrim() -> CaseResult {
    let root = io(File::open("/"))?;
    let range = [0u64, u64::MAX, 0];
    let trim = || ioctl(root.as_raw_fd(), FITRIM, range.as_ptr() as u64);
    refused("FITRIM", trim(), EOPNOTSUPP)?;
    as_user(|| refused("a user's FITRIM", trim(), EPERM))?;
    let disk = whole_disks()?.into_iter().next().ok_or("no disk in /proc/partitions")?;
    let node = io(File::open(format!("/dev/{disk}")))?;
    let span = [0u64, 4096];
    refused("BLKDISCARD on a node open for reading", ioctl(node.as_raw_fd(), BLKDISCARD, span.as_ptr() as u64), EBADF)
}

/// The whole disks `/proc/partitions` (proc(5)) lists, and its block counts.
fn partitions() -> Result<Vec<(String, u64)>, String> {
    let text = fs::read_to_string("/proc/partitions").map_err(|e| format!("reading /proc/partitions: {e}"))?;
    Ok(text.lines().skip(2).filter_map(|row| {
        let fields: Vec<&str> = row.split_whitespace().collect();
        Some((fields.get(3)?.to_string(), fields.get(2)?.parse().ok()?))
    }).collect())
}

fn whole_disks() -> Result<Vec<String>, String> {
    Ok(partitions()?.into_iter().map(|(name, _)| name)
        .filter(|name| !name.trim_start_matches("disk").contains('p')).collect())
}

fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap_or_default())
}

/// A free, aligned range of `sectors` on a GPT disk (the UEFI specification's
/// header at LBA 1 and its entry array), in sectors.
fn free_range(node: &File, sector: u64, sectors: u64) -> Result<Option<u64>, String> {
    let mut header = vec![0u8; sector as usize];
    io(node.read_exact_at(&mut header, sector))?;
    if &header[..8] != b"EFI PART" {
        return Ok(None);
    }
    let (first_usable, last_usable, array) = (u64_at(&header, 40), u64_at(&header, 48), u64_at(&header, 72));
    let count = u32::from_le_bytes(header[80..84].try_into().unwrap_or_default()) as usize;
    let size = u32::from_le_bytes(header[84..88].try_into().unwrap_or_default()) as usize;
    let mut entries = vec![0u8; count * size];
    io(node.read_exact_at(&mut entries, array * sector))?;
    let used: Vec<(u64, u64)> = entries.chunks(size.max(1)).filter(|entry| entry.len() >= 48 && entry[..16] != [0; 16])
        .map(|entry| (u64_at(entry, 32), u64_at(entry, 40))).collect();
    let align = (1 << 20) / sector;
    let up = |lba: u64| lba.div_ceil(align) * align;
    let starts = std::iter::once(up(first_usable)).chain(used.iter().map(|(_, last)| up(last + 1)));
    let free = |start: u64| start + sectors - 1 <= last_usable
        && used.iter().all(|&(first, last)| start + sectors <= first || start > last);
    Ok(starts.filter(|&start| free(start)).min())
}

/// `struct blkpg_ioctl_arg` and `struct blkpg_partition` (ioctl_list(2)).
#[repr(C)]
struct BlkpgArg {
    op: i32,
    flags: i32,
    datalen: i32,
    data: u64,
}

#[repr(C)]
struct BlkpgPartition {
    start: i64,
    length: i64,
    pno: i32,
    devname: [u8; 64],
    volname: [u8; 64],
}

pub(super) fn blkpg(fd: i32, op: i32, pno: i32, start: u64, length: u64) -> i64 {
    let partition = BlkpgPartition { start: start as i64, length: length as i64, pno, devname: [0; 64], volname: [0; 64] };
    let datalen = core::mem::size_of::<BlkpgPartition>() as i32;
    let arg = BlkpgArg { op, flags: 0, datalen, data: &partition as *const BlkpgPartition as u64 };
    ioctl(fd, BLKPG, &arg as *const BlkpgArg as u64)
}

pub(super) fn size_of_node(path: &str) -> Result<u64, String> {
    let node = File::open(path).map_err(|e| format!("open {path}: {e}"))?;
    let mut size = 0u64;
    ok("BLKGETSIZE64", ioctl(node.as_raw_fd(), BLKGETSIZE64, &mut size as *mut u64 as u64))?;
    Ok(size)
}

/// Removes the partition the case added from the kernel's table if it fails.
struct Added<'a>(&'a File, i32);

impl Drop for Added<'_> {
    fn drop(&mut self) {
        blkpg(self.0.as_raw_fd(), BLKPG_DEL_PARTITION, self.1, 0, 0);
    }
}

/// BLKPG adds, resizes, and deletes a partition in free space of a GPT disk.
/// The kernel's copy of the table changes; the disk's bytes stay as they were.
pub(super) fn blkpg_partition() -> CaseResult {
    const PNO: i32 = 200;
    const MIB: u64 = 1 << 20;
    for disk in whole_disks()? {
        let node = io(File::open(format!("/dev/{disk}")))?;
        let fd = node.as_raw_fd();
        let mut sector = 0i32;
        ok("BLKSSZGET", ioctl(fd, BLKSSZGET, &mut sector as *mut i32 as u64))?;
        let sector = sector as u64;
        let Some(first) = free_range(&node, sector, 2 * MIB / sector)? else { continue };
        let start = first * sector;
        let part = format!("{disk}p{PNO}");
        check(partitions()?.iter().all(|(name, _)| *name != part), "the test's partition number is taken")?;
        ok("BLKPG add", blkpg(fd, BLKPG_ADD_PARTITION, PNO, start, MIB))?;
        let added = Added(&node, PNO);
        let listed = partitions()?;
        check(listed.iter().any(|(name, blocks)| *name == part && *blocks == 1024), "the partition is not listed")?;
        check(size_of_node(&format!("/dev/{part}"))? == MIB, "the added partition's size")?;
        refused("an add of a taken number", blkpg(fd, BLKPG_ADD_PARTITION, PNO, start + MIB, MIB), EBUSY)?;
        refused("an overlapping add", blkpg(fd, BLKPG_ADD_PARTITION, PNO + 1, start, MIB), EBUSY)?;
        refused("an unaligned add", blkpg(fd, BLKPG_ADD_PARTITION, PNO + 1, start + MIB + 1, sector), EINVAL)?;
        refused("a resize that moves the start", blkpg(fd, BLKPG_RESIZE_PARTITION, PNO, start + sector, MIB), EINVAL)?;
        ok("BLKPG resize", blkpg(fd, BLKPG_RESIZE_PARTITION, PNO, start, 2 * MIB))?;
        check(size_of_node(&format!("/dev/{part}"))? == 2 * MIB, "the resized partition's size")?;
        let slice = io(File::open(format!("/dev/{part}")))?;
        refused("BLKPG on a partition", blkpg(slice.as_raw_fd(), BLKPG_ADD_PARTITION, PNO + 1, 0, MIB), EINVAL)?;
        drop(slice);
        as_user(|| refused("a user's BLKPG", blkpg(fd, BLKPG_DEL_PARTITION, PNO, 0, 0), EPERM))?;
        ok("BLKPG delete", blkpg(fd, BLKPG_DEL_PARTITION, PNO, 0, 0))?;
        core::mem::forget(added);
        refused("a deleted partition's node", open_errno(&format!("/dev/{part}"), 0), ENOENT)?;
        return refused("a second delete", blkpg(fd, BLKPG_DEL_PARTITION, PNO, 0, 0), ENXIO);
    }
    Err("no GPT disk has 2 MiB of aligned free space".into())
}

fn ino(path: &str) -> Result<u64, String> {
    fs::symlink_metadata(path).map(|meta| meta.ino()).map_err(|e| format!("stat {path}: {e}"))
}

/// RENAME_EXCHANGE swaps two names in one step, across directories and kinds.
pub(super) fn rename_exchange() -> CaseResult {
    let dir = Scratch::new("exchange")?;
    let (a, b) = (dir.at("a"), dir.at("b"));
    io(fs::write(&a, b"A"))?;
    io(fs::write(&b, b"B"))?;
    let (ino_a, ino_b) = (ino(&a)?, ino(&b)?);
    ok("exchange", renameat2(&a, &b, RENAME_EXCHANGE))?;
    check(io(fs::read(&a))? == b"B" && io(fs::read(&b))? == b"A", "contents not swapped")?;
    check(ino(&a)? == ino_b && ino(&b)? == ino_a, "inodes not swapped")?;
    ok("exchange with itself", renameat2(&a, &a, RENAME_EXCHANGE))?;
    refused("exchange with a missing name", renameat2(&a, &dir.at("none"), RENAME_EXCHANGE), ENOENT)?;
    refused("EXCHANGE with NOREPLACE", renameat2(&a, &b, RENAME_EXCHANGE | RENAME_NOREPLACE), EINVAL)?;

    // A file and a directory, in different parents.
    let (left, right) = (dir.at("left"), dir.at("right"));
    io(fs::create_dir(&left))?;
    io(fs::create_dir(&right))?;
    let (file, sub) = (format!("{left}/file"), format!("{right}/sub"));
    io(fs::write(&file, b"F"))?;
    io(fs::create_dir(&sub))?;
    io(fs::write(format!("{sub}/child"), b"C"))?;
    ok("exchange a file and a directory", renameat2(&file, &sub, RENAME_EXCHANGE))?;
    check(io(fs::read(format!("{file}/child")))? == b"C", "the directory's child")?;
    check(io(fs::read(&sub))? == b"F", "the file under its new name")?;
    check(ino(&format!("{file}/.."))? == ino(&left)?, "the moved directory's parent")?;
    refused("exchange into its own subtree", renameat2(&left, &format!("{file}/child"), RENAME_EXCHANGE), EINVAL)?;

    // Both names stay present while another process exchanges them.
    let (a_child, b_child) = (a.clone(), b.clone());
    let child = match libbreenix::process::fork()? {
        libbreenix::process::ForkResult::Child => {
            let failed = (0..300).any(|_| renameat2(&a_child, &b_child, RENAME_EXCHANGE) != 0);
            libbreenix::process::exit(i32::from(failed))
        }
        libbreenix::process::ForkResult::Parent(pid) => pid.raw() as i32,
    };
    let mut missing = 0;
    let mut status = 0;
    loop {
        missing += [&a, &b].iter().filter(|name| fs::symlink_metadata(name).is_err()).count();
        if libbreenix::process::waitpid(child, &mut status, libbreenix::process::WNOHANG)?.raw() != 0 {
            break;
        }
    }
    check(status == 0, &format!("the exchanging child exited {status}"))?;
    check(missing == 0, &format!("a name was missing {missing} times during exchanges"))
}
