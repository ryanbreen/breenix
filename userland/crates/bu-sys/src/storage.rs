//! File and block-device controls for chattr, lsattr, filefrag, fstrim,
//! blkdiscard, partx, addpart, delpart, resizepart, and exch.
//!
//! Breenix and Linux take the same requests: the inode flags of
//! ioctl_iflags(2), FIEMAP and FIBMAP, FITRIM, BLKDISCARD, BLKPG, and
//! renameat2(2)'s RENAME_EXCHANGE (Breenix PR #4386, which names the source of
//! each). The request numbers and argument layouts come from the rust-lang
//! libc crate's linux_like bindings where it has them (FS_IOC_GETFLAGS,
//! FS_IOC_SETFLAGS, FS_IOC_GETVERSION, FS_IOC_SETVERSION, RENAME_EXCHANGE, and
//! the renameat2 system call numbers), from Breenix's own interface where it
//! defines them (FS_IOC_FIEMAP, FIBMAP, FITRIM, BLKDISCARD, BLKPG and its two
//! structures), and from man pages for the structures (ioctl_xfs_fsgetxattr(2)
//! for `struct fsxattr`, fstrim(8) for `struct fstrim_range`). The rest were
//! observed as black boxes: strace 6.13 (`-X raw`) of the e2fsprogs 1.47.2 and
//! util-linux 2.41.5 commands in the pinned Debian capture image, on a Linux
//! 7.0.14 loop-mounted ext4 image and loop disk, recorded FIGETBSZ 0x2, the
//! extent status cache request 0xc020662a and FIEMAP_FLAG_CACHE 0x4 (filefrag
//! -E and -P),
//! FS_IOC_FSGETXATTR 0x801c581f, FS_IOC_FSSETXATTR 0x401c5820, BLKSECDISCARD
//! 0x127d, and BLKZEROOUT 0x127f, each with the argument it passed.
//!
//! macOS and FreeBSD keep three of the flags in `st_flags` (chflags(2)), and
//! macOS exchanges two names with renamex_np(2)'s RENAME_SWAP; the constants
//! are the libc crate's apple and freebsdlike bindings. The other requests
//! are Linux's and Breenix's alone, so there they report Unsupported.
#[cfg(target_os = "breenix")]
use libbreenix::syscall::{nr, raw};
use std::{fs::File, io, os::fd::AsRawFd, path::Path};

/// ioctl_iflags(2)'s flags, as the ext4 inode layout (kernel documentation,
/// "ext4 Data Structures and Algorithms", the inode's i_flags table) gives
/// their values. NOCOW and DAX are not in that table; their bits were
/// observed with lsattr on btrfs (`C`) and ext4 (`x`) in the image above.
pub mod flag {
    pub const SECRM: u32 = 0x1;
    pub const UNRM: u32 = 0x2;
    pub const COMPR: u32 = 0x4;
    pub const SYNC: u32 = 0x8;
    pub const IMMUTABLE: u32 = 0x10;
    pub const APPEND: u32 = 0x20;
    pub const NODUMP: u32 = 0x40;
    pub const NOATIME: u32 = 0x80;
    pub const NOCOMP: u32 = 0x400;
    pub const ENCRYPT: u32 = 0x800;
    pub const INDEX: u32 = 0x1000;
    pub const JOURNAL_DATA: u32 = 0x4000;
    pub const NOTAIL: u32 = 0x8000;
    pub const DIRSYNC: u32 = 0x10000;
    pub const TOPDIR: u32 = 0x20000;
    pub const EXTENTS: u32 = 0x80000;
    pub const VERITY: u32 = 0x100000;
    pub const NOCOW: u32 = 0x800000;
    pub const DAX: u32 = 0x2000000;
    pub const INLINE_DATA: u32 = 0x10000000;
    pub const PROJINHERIT: u32 = 0x20000000;
    pub const CASEFOLD: u32 = 0x40000000;
}

#[cfg(any(target_os = "breenix", target_os = "linux"))]
const FS_IOC_GETFLAGS: u64 = 0x8008_6601;
#[cfg(any(target_os = "breenix", target_os = "linux"))]
const FS_IOC_SETFLAGS: u64 = 0x4008_6602;
const FS_IOC_GETVERSION: u64 = 0x8008_7601;
const FS_IOC_SETVERSION: u64 = 0x4008_7602;
const FS_IOC_FSGETXATTR: u64 = 0x801c_581f;
const FS_IOC_FSSETXATTR: u64 = 0x401c_5820;
const FS_IOC_FIEMAP: u64 = 0xc020_660b;
const EXT4_IOC_GET_ES_CACHE: u64 = 0xc020_662a;
const FIBMAP: u64 = 1;
const FIGETBSZ: u64 = 2;
const FITRIM: u64 = 0xc018_5879;
const BLKDISCARD: u64 = 0x1277;
const BLKSECDISCARD: u64 = 0x127d;
const BLKZEROOUT: u64 = 0x127f;
const BLKPG: u64 = 0x1269;

/// One ioctl(2) whose argument is the pointer `arg`.
#[cfg(any(target_os = "breenix", target_os = "linux"))]
fn control(file: &File, request: u64, arg: *mut u8) -> io::Result<i64> {
    #[cfg(target_os = "breenix")]
    {
        // SAFETY: each caller passes a request from the list above with a
        // pointer to a live, exclusive object of the layout that request uses.
        let ret = unsafe {
            raw::syscall3(nr::IOCTL, file.as_raw_fd() as u64, request, arg as u64)
        } as i64;
        if ret < 0 {
            return Err(io::Error::from_raw_os_error(-ret as i32));
        }
        Ok(ret)
    }
    #[cfg(target_os = "linux")]
    {
        extern "C" {
            fn ioctl(fd: i32, request: usize, ...) -> i32;
        }
        // SAFETY: as above; the object outlives the synchronous call.
        let ret = unsafe { ioctl(file.as_raw_fd(), request as usize, arg) };
        if ret < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ret.into())
    }
}

/// Hosts without these requests answer as Linux does for a file whose driver
/// lacks one: ENOTTY, which is 25 on macOS and FreeBSD as well.
#[cfg(not(any(target_os = "breenix", target_os = "linux")))]
fn control(_: &File, _: u64, _: *mut u8) -> io::Result<i64> {
    Err(io::Error::from_raw_os_error(25))
}

fn word(file: &File, request: u64, value: u32) -> io::Result<u32> {
    // ioctl_iflags(2): the flags travel in an int, whatever the request's size
    // field says. The version requests take the same int.
    let mut word = value;
    control(file, request, &mut word as *mut u32 as *mut u8)?;
    Ok(word)
}

/// The file's inode flags.
#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub fn flags(file: &File) -> io::Result<u32> {
    word(file, FS_IOC_GETFLAGS, 0)
}

/// Replace the file's inode flags.
#[cfg(any(target_os = "breenix", target_os = "linux"))]
pub fn set_flags(file: &File, flags: u32) -> io::Result<()> {
    word(file, FS_IOC_SETFLAGS, flags).map(drop)
}

#[cfg(any(target_os = "macos", target_os = "freebsd"))]
mod bsd {
    #[cfg(target_os = "macos")]
    pub type Word = u32;
    #[cfg(target_os = "freebsd")]
    pub type Word = std::ffi::c_ulong;
    pub const UF_NODUMP: Word = 0x1;
    pub const UF_IMMUTABLE: Word = 0x2;
    pub const UF_APPEND: Word = 0x4;
    pub const SF_IMMUTABLE: Word = 0x20000;
    pub const SF_APPEND: Word = 0x40000;
    #[cfg(target_os = "macos")]
    pub const EOPNOTSUPP: i32 = 102;
    #[cfg(target_os = "freebsd")]
    pub const EOPNOTSUPP: i32 = 45;
    extern "C" {
        pub fn fchflags(fd: i32, flags: Word) -> i32;
    }
}

/// The three flags the host keeps in st_flags, as inode flags.
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub fn flags(file: &File) -> io::Result<u32> {
    #[cfg(target_os = "macos")]
    use std::os::macos::fs::MetadataExt;
    #[cfg(target_os = "freebsd")]
    use std::os::freebsd::fs::MetadataExt;
    let st = file.metadata()?.st_flags() as bsd::Word;
    let mut out = 0;
    for (host, inode) in [
        (bsd::UF_NODUMP, flag::NODUMP),
        (bsd::UF_IMMUTABLE | bsd::SF_IMMUTABLE, flag::IMMUTABLE),
        (bsd::UF_APPEND | bsd::SF_APPEND, flag::APPEND),
    ] {
        if st & host != 0 {
            out |= inode;
        }
    }
    Ok(out)
}

/// Set the three flags the host keeps; others are Unsupported. The owner's
/// flags are used, since clearing a system flag can need single-user mode.
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
pub fn set_flags(file: &File, flags: u32) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    use std::os::macos::fs::MetadataExt;
    #[cfg(target_os = "freebsd")]
    use std::os::freebsd::fs::MetadataExt;
    if flags & !(flag::NODUMP | flag::IMMUTABLE | flag::APPEND) != 0 {
        return Err(io::Error::from_raw_os_error(bsd::EOPNOTSUPP));
    }
    let mut st = file.metadata()?.st_flags() as bsd::Word;
    for (bit, host) in [
        (flag::NODUMP, bsd::UF_NODUMP),
        (flag::IMMUTABLE, bsd::UF_IMMUTABLE),
        (flag::APPEND, bsd::UF_APPEND),
    ] {
        if flags & bit != 0 {
            st |= host;
        } else {
            st &= !host;
        }
    }
    if flags & flag::IMMUTABLE == 0 {
        st &= !bsd::SF_IMMUTABLE;
    }
    if flags & flag::APPEND == 0 {
        st &= !bsd::SF_APPEND;
    }
    // SAFETY: fchflags(2) takes a descriptor and a word; it reads no memory.
    if unsafe { bsd::fchflags(file.as_raw_fd(), st) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The file's version (generation) number, FS_IOC_GETVERSION.
pub fn version(file: &File) -> io::Result<u32> {
    word(file, FS_IOC_GETVERSION, 0)
}

pub fn set_version(file: &File, version: u32) -> io::Result<()> {
    word(file, FS_IOC_SETVERSION, version).map(drop)
}

/// `struct fsxattr` (ioctl_xfs_fsgetxattr(2)), 28 bytes.
#[repr(C)]
#[derive(Default)]
struct Fsxattr {
    xflags: u32,
    extsize: u32,
    nextents: u32,
    projid: u32,
    cowextsize: u32,
    pad: [u8; 8],
}

/// The file's project number, from FS_IOC_FSGETXATTR.
pub fn project(file: &File) -> io::Result<u32> {
    let mut attr = Fsxattr::default();
    control(file, FS_IOC_FSGETXATTR, &mut attr as *mut Fsxattr as *mut u8)?;
    Ok(attr.projid)
}

/// Read the extended attributes, change the project, and write them back,
/// as ioctl_xfs_fsgetxattr(2) describes the pair.
pub fn set_project(file: &File, project: u32) -> io::Result<()> {
    let mut attr = Fsxattr::default();
    control(file, FS_IOC_FSGETXATTR, &mut attr as *mut Fsxattr as *mut u8)?;
    attr.projid = project;
    attr.pad = [0; 8];
    control(file, FS_IOC_FSSETXATTR, &mut attr as *mut Fsxattr as *mut u8).map(drop)
}

/// One `struct fiemap_extent`: byte offsets and length, and its flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Extent {
    pub logical: u64,
    pub physical: u64,
    pub length: u64,
    pub flags: u32,
}

/// FIEMAP's flags, as Breenix defines them (PR #4386) for LAST, UNKNOWN,
/// DELALLOC, SYNC, and XATTR; the others were read back from FIEMAP on the
/// observation image (an fallocated ext4 file, a btrfs inline file).
pub mod fiemap {
    pub const FLAG_SYNC: u32 = 0x1;
    pub const FLAG_XATTR: u32 = 0x2;
    pub const FLAG_CACHE: u32 = 0x4;
    pub const LAST: u32 = 0x1;
    pub const UNKNOWN: u32 = 0x2;
    pub const DELALLOC: u32 = 0x4;
    pub const NOT_ALIGNED: u32 = 0x100;
    pub const DATA_INLINE: u32 = 0x200;
    pub const UNWRITTEN: u32 = 0x800;
    pub const MERGED: u32 = 0x1000;
}

/// `struct fiemap` with room for `count` extents after its 32-byte header.
#[repr(C)]
struct FiemapHeader {
    start: u64,
    length: u64,
    flags: u32,
    mapped: u32,
    count: u32,
    reserved: u32,
}

/// `struct fiemap_extent`, 56 bytes.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FiemapExtent {
    logical: u64,
    physical: u64,
    length: u64,
    reserved64: [u64; 2],
    flags: u32,
    reserved: [u32; 3],
}

/// Map up to `count` extents from byte `start` to the end of the file. The
/// result is the request's flags as the kernel left them and the extents;
/// with `count` 0, only the number of extents (in `mapped`).
pub fn map_extents(
    file: &File,
    start: u64,
    flags: u32,
    count: u32,
) -> io::Result<(u32, u32, Vec<Extent>)> {
    fiemap(file, FS_IOC_FIEMAP, start, flags, count)
}

/// The same map from ext4's extent status cache (filefrag -E), a request
/// with FIEMAP's layout.
pub fn map_status_cache(file: &File, start: u64, count: u32) -> io::Result<(u32, u32, Vec<Extent>)> {
    fiemap(file, EXT4_IOC_GET_ES_CACHE, start, 0, count)
}

fn fiemap(
    file: &File,
    request_number: u64,
    start: u64,
    flags: u32,
    count: u32,
) -> io::Result<(u32, u32, Vec<Extent>)> {
    #[repr(C)]
    struct Request {
        header: FiemapHeader,
        extents: [FiemapExtent; 64],
    }
    let count = count.min(64);
    let mut request = Request {
        header: FiemapHeader {
            start,
            length: u64::MAX,
            flags,
            mapped: 0,
            count,
            reserved: 0,
        },
        extents: [FiemapExtent::default(); 64],
    };
    control(file, request_number, &mut request as *mut Request as *mut u8)?;
    let mapped = request.header.mapped;
    let extents = request.extents[..mapped.min(count) as usize]
        .iter()
        .map(|e| Extent {
            logical: e.logical,
            physical: e.physical,
            length: e.length,
            flags: e.flags,
        })
        .collect();
    Ok((request.header.flags, mapped, extents))
}

/// FIBMAP: the device block that holds file block `block`, 0 for a hole.
pub fn block_map(file: &File, block: u32) -> io::Result<u32> {
    word(file, FIBMAP, block)
}

/// FIGETBSZ: the filesystem's block size.
pub fn block_size(file: &File) -> io::Result<u32> {
    word(file, FIGETBSZ, 0)
}

/// `struct fstrim_range` (fstrim(8)): start, len, and minlen in bytes.
#[repr(C)]
struct FstrimRange {
    start: u64,
    len: u64,
    minlen: u64,
}

/// FITRIM on the filesystem holding `dir`: the bytes it passed down for
/// discard.
pub fn trim(dir: &File, start: u64, len: u64, minimum: u64) -> io::Result<u64> {
    let mut range = FstrimRange {
        start,
        len,
        minlen: minimum,
    };
    control(dir, FITRIM, &mut range as *mut FstrimRange as *mut u8)?;
    Ok(range.len)
}

/// The three ways to clear a byte range of a block device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Clear {
    Discard,
    Secure,
    Zero,
}

/// Discard, securely discard, or zero `len` bytes at `offset` of a device
/// open for writing. Each request takes a `uint64_t[2]` of the offset and
/// the length.
pub fn clear(device: &File, how: Clear, offset: u64, len: u64) -> io::Result<()> {
    let request = match how {
        Clear::Discard => BLKDISCARD,
        Clear::Secure => BLKSECDISCARD,
        Clear::Zero => BLKZEROOUT,
    };
    let mut range = [offset, len];
    control(device, request, range.as_mut_ptr() as *mut u8).map(drop)
}

/// BLKPG's operations on a whole disk's partition table in the kernel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Partition {
    Add,
    Delete,
    Resize,
}

/// `struct blkpg_ioctl_arg`: op, flags, the size of the data, and a pointer.
#[repr(C)]
struct BlkpgArg {
    op: i32,
    flags: i32,
    datalen: i32,
    data: *mut BlkpgPartition,
}

/// `struct blkpg_partition`: start and length in bytes, the number, and two
/// names the request leaves empty.
#[repr(C)]
struct BlkpgPartition {
    start: i64,
    length: i64,
    pno: i32,
    devname: [u8; 64],
    volname: [u8; 64],
}

/// Ask the kernel to add, delete, or resize partition `number` of the disk
/// open as `disk`, with its start and length in bytes (ignored by Delete).
pub fn partition(disk: &File, op: Partition, number: i32, start: i64, length: i64) -> io::Result<()> {
    let mut part = BlkpgPartition {
        start,
        length,
        pno: number,
        devname: [0; 64],
        volname: [0; 64],
    };
    let mut arg = BlkpgArg {
        op: match op {
            Partition::Add => 1,
            Partition::Delete => 2,
            Partition::Resize => 3,
        },
        flags: 0,
        datalen: std::mem::size_of::<BlkpgPartition>() as i32,
        data: &mut part,
    };
    control(disk, BLKPG, &mut arg as *mut BlkpgArg as *mut u8).map(drop)
}

/// Exchange two names atomically: renameat2(2) with RENAME_EXCHANGE on
/// Breenix and Linux, renamex_np(2) with RENAME_SWAP on macOS.
pub fn exchange(old: &Path, new: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let old = CString::new(old.as_os_str().as_bytes())?;
    let new = CString::new(new.as_os_str().as_bytes())?;
    swap(&old, &new)
}

#[cfg(target_os = "breenix")]
fn swap(old: &std::ffi::CStr, new: &std::ffi::CStr) -> io::Result<()> {
    const AT_FDCWD: u64 = -100i64 as u64;
    const RENAME_EXCHANGE: u64 = 2;
    // SAFETY: both terminated names outlive the call, which only reads them.
    let ret = unsafe {
        raw::syscall5(
            nr::RENAMEAT2,
            AT_FDCWD,
            old.as_ptr() as u64,
            AT_FDCWD,
            new.as_ptr() as u64,
            RENAME_EXCHANGE,
        )
    } as i64;
    if ret < 0 {
        return Err(io::Error::from_raw_os_error(-ret as i32));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn swap(old: &std::ffi::CStr, new: &std::ffi::CStr) -> io::Result<()> {
    extern "C" {
        fn syscall(number: i64, ...) -> i64;
    }
    #[cfg(target_arch = "x86_64")]
    const SYS_RENAMEAT2: i64 = 316;
    #[cfg(target_arch = "aarch64")]
    const SYS_RENAMEAT2: i64 = 276;
    const AT_FDCWD: i64 = -100;
    const RENAME_EXCHANGE: u32 = 2;
    // SAFETY: both terminated names outlive the call, which only reads them.
    let ret = unsafe {
        syscall(
            SYS_RENAMEAT2,
            AT_FDCWD,
            old.as_ptr(),
            AT_FDCWD,
            new.as_ptr(),
            RENAME_EXCHANGE,
        )
    };
    if ret < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn swap(old: &std::ffi::CStr, new: &std::ffi::CStr) -> io::Result<()> {
    extern "C" {
        fn renamex_np(old: *const std::ffi::c_char, new: *const std::ffi::c_char, flags: u32)
            -> i32;
    }
    const RENAME_SWAP: u32 = 2;
    // SAFETY: both terminated names outlive the call, which only reads them.
    if unsafe { renamex_np(old.as_ptr(), new.as_ptr(), RENAME_SWAP) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(target_os = "breenix", target_os = "linux", target_os = "macos")))]
fn swap(_: &std::ffi::CStr, _: &std::ffi::CStr) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The layouts the requests encode in their size fields.
    #[test]
    fn structures_have_the_sizes_their_requests_name() {
        assert_eq!(std::mem::size_of::<Fsxattr>(), 0x1c);
        assert_eq!(std::mem::size_of::<FiemapHeader>(), 0x20);
        assert_eq!(std::mem::size_of::<FiemapExtent>(), 56);
        assert_eq!(std::mem::size_of::<FstrimRange>(), 0x18);
        assert_eq!(std::mem::size_of::<BlkpgPartition>(), 152);
        assert_eq!((FS_IOC_FSGETXATTR >> 16) & 0x3fff, 0x1c);
        assert_eq!((FITRIM >> 16) & 0x3fff, 0x18);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn exchange_swaps_two_names() {
        let dir = std::env::temp_dir().join(format!("bu-sys-exchange-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::write(&a, "one").unwrap();
        std::fs::create_dir(&b).unwrap();
        exchange(&a, &b).unwrap();
        assert!(a.is_dir());
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "one");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
