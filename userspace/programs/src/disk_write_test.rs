//! Writes through disk and partition nodes, on an ARM64 QEMU boot with a second
//! virtio disk (docs/suites/README.md, "Disk write test"). It writes only to a
//! disk that begins with the mark `scripts/disk-write-scratch.sh` puts there,
//! and no suite runs it.
//!
//! The scratch disk carries an empty BreenFS volume at `VOLUME`. This program
//! gives the disk its partition table.
use libbreenix::fs as sysfs;
use libbreenix::syscall::{nr, raw};
use std::fs::{self, File, OpenOptions};
use std::io::{Error, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};

const MARK: &[u8] = b"BREENIX DISK WRITE TEST SCRATCH\n";
const SECTOR: u64 = 512;
/// The two partitions, as first sector and sectors. The script has the second.
const PLAIN: (u32, u32) = (2048, 2048);
const VOLUME: (u32, u32) = (8192, 131_072);

/// ioctl_list(2) and blockdev(8).
const BLKROSET: u64 = 0x125d;
const BLKROGET: u64 = 0x125e;
const BLKRRPART: u64 = 0x125f;
const BLKGETSIZE64: u64 = 0x8008_1272;

/// libbreenix::fs::O_PATH.
const O_PATH: i32 = 0x20_0000;

const EBUSY: i32 = 16;
const EEXIST: i32 = 17;
const EINVAL: i32 = 22;
const ENOSPC: i32 = 28;
const EROFS: i32 = 30;

type Checked = Result<(), String>;

fn want(cond: bool, what: &str) -> Checked {
    if cond { Ok(()) } else { Err(what.into()) }
}

fn ok<T>(what: &str, result: Result<T, Error>) -> Result<T, String> {
    result.map_err(|error| format!("{what}: {error}"))
}

fn refused<T>(what: &str, result: Result<T, Error>, errno: i32) -> Checked {
    match result {
        Err(error) if error.raw_os_error() == Some(errno) => Ok(()),
        Err(error) => Err(format!("{what}: expected errno {errno}, got {error}")),
        Ok(_) => Err(format!("{what}: expected errno {errno}, and it succeeded")),
    }
}

fn ioctl(file: &File, request: u64, arg: u64) -> Result<(), Error> {
    // SAFETY: each caller passes the argument its request takes.
    let result = unsafe { raw::syscall3(nr::IOCTL, file.as_raw_fd() as u64, request, arg) } as i64;
    if result < 0 { Err(Error::from_raw_os_error(-result as i32)) } else { Ok(()) }
}

fn set_read_only(file: &File, value: i32) -> Result<(), Error> {
    ioctl(file, BLKROSET, &value as *const i32 as u64)
}

fn reading(path: &str) -> Result<File, Error> {
    File::open(path)
}

fn writing(path: &str) -> Result<File, Error> {
    OpenOptions::new().read(true).write(true).open(path)
}

fn size(file: &File) -> Result<u64, String> {
    let mut size = 0u64;
    ok("BLKGETSIZE64", ioctl(file, BLKGETSIZE64, &mut size as *mut u64 as u64))?;
    Ok(size)
}

/// The whole disk with the mark. Two of them are an error.
fn scratch() -> Result<String, String> {
    let mut found = Vec::new();
    for number in 0..=u8::MAX {
        let path = format!("/dev/disk{number}");
        let Ok(mut disk) = reading(&path) else { continue };
        let mut start = [0; MARK.len()];
        ok("read a disk's first bytes", disk.read_exact(&mut start))?;
        if start == MARK {
            found.push(path);
        }
    }
    match &found[..] {
        [path] => Ok(path.clone()),
        _ => Err(format!("disks marked for the write test: {found:?}")),
    }
}

/// A write that starts and ends inside sectors changes its own bytes alone.
fn bytes_and_ends(path: &str) -> Checked {
    let new = OpenOptions::new().read(true).write(true).create_new(true).open(path);
    refused("open the disk with O_CREAT and O_EXCL", new, EEXIST)?;
    let mut disk = ok("open the disk for writing", writing(path))?;
    let mut expected = vec![0u8; 4 * SECTOR as usize];
    let base = 64 * SECTOR;
    for (at, byte) in expected.iter_mut().enumerate() {
        *byte = at as u8 ^ 0x5a;
    }
    ok("write four sectors", disk.write_all_at(&expected, base))?;
    let patch = [0xee; 900];
    ok("write across sectors", disk.write_all_at(&patch, base + 300))?;
    expected[300..1200].copy_from_slice(&patch);
    let mut found = vec![0; expected.len()];
    ok("read back", ok("open the disk for reading", reading(path))?.read_exact_at(&mut found, base))?;
    want(found == expected, "a write inside sectors changed other bytes, or not its own")?;

    // The position moves with read and write, and not with pwrite.
    ok("lseek", disk.seek(SeekFrom::Start(base + 10)))?;
    ok("write at the position", disk.write_all(b"position"))?;
    want(ok("lseek", disk.stream_position())? == base + 18, "the position after a write")?;
    let mut back = [0; 8];
    ok("pread", disk.read_exact_at(&mut back, base + 10))?;
    want(&back == b"position", "the bytes written at the position")?;

    let end = size(&disk)?;
    want(ok("lseek to the end", disk.seek(SeekFrom::End(-4)))? == end - 4, "lseek from the end")?;
    want(ok("write over the end", disk.write(b"12345678"))? == 4, "a write stops at the end")?;
    refused("write at the end", disk.write(b"x"), ENOSPC)?;
    want(ok("read at the end", disk.read(&mut back))? == 0, "a read at the end gave bytes")?;
    refused("lseek past the end", disk.seek(SeekFrom::Start(end + 1)), EINVAL)?;
    ok("fsync", disk.sync_all())
}

fn read_only(path: &str) -> Checked {
    let disk = ok("open the disk", reading(path))?;
    ok("BLKROSET 1", set_read_only(&disk, 1))?;
    let mut value = -1i32;
    ok("BLKROGET", ioctl(&disk, BLKROGET, &mut value as *mut i32 as u64))?;
    let opened = writing(path);
    ok("BLKROSET 0", set_read_only(&disk, 0))?;
    want(value == 1, "BLKROGET after BLKROSET 1")?;
    refused("open a read-only disk for writing", opened, EROFS)?;
    ok("open the disk once it is writable again", writing(path)).map(drop)
}

/// A master boot record (UEFI 2.10 section 5.2.1) with the two partitions.
fn write_table(path: &str) -> Checked {
    let disk = ok("open the disk for writing", writing(path))?;
    let mut sector = [0u8; SECTOR as usize];
    ok("read the first sector", disk.read_exact_at(&mut sector, 0))?;
    sector[446..].fill(0);
    for (record, (first, sectors)) in sector[446..510].chunks_exact_mut(16).zip([PLAIN, VOLUME]) {
        record[4] = 0x83;
        record[8..12].copy_from_slice(&first.to_le_bytes());
        record[12..].copy_from_slice(&sectors.to_le_bytes());
    }
    sector[510..].copy_from_slice(&[0x55, 0xaa]);
    ok("write the partition table", disk.write_all_at(&sector, 0))?;
    // As fdisk does it: through the descriptor that wrote the table.
    ok("BLKRRPART", ioctl(&disk, BLKRRPART, 0))
}

fn partitions(path: &str) -> Checked {
    let (plain, volume) = (format!("{path}p1"), format!("{path}p2"));
    want(reading(&plain).is_err(), "a partition has a node before the table is written")?;
    write_table(path)?;
    let listed = ok("read /proc/partitions", fs::read_to_string("/proc/partitions"))?;
    for (node, (_, sectors)) in [(&plain, PLAIN), (&volume, VOLUME)] {
        let name = node.trim_start_matches("/dev/");
        let blocks = (sectors / 2).to_string();
        want(listed.lines().any(|row| row.split_whitespace().skip(2).eq([blocks.as_str(), name])), &format!("{name} in {listed}"))?;
        want(size(&ok("open a partition", reading(node))?)? == u64::from(sectors) * SECTOR, "a partition's size")?;
    }

    let disk = ok("open the disk for reading", reading(path))?;
    let part = ok("open the partition for writing", writing(&plain))?;
    ok("write to the partition", part.write_all_at(b"through the partition", 1000))?;
    let mut found = [0; 21];
    ok("read it from the disk", disk.read_exact_at(&mut found, u64::from(PLAIN.0) * SECTOR + 1000))?;
    want(&found == b"through the partition", "the disk does not show the partition's write")?;
    let last = u64::from(PLAIN.1) * SECTOR;
    want(ok("write over the partition's end", part.write_at(&[7; 600], last - 88))? == 88, "a write left its partition")?;
    refused("BLKRRPART with a partition open for writing", ioctl(&disk, BLKRRPART, 0), EBUSY)?;
    drop(part);
    ok("BLKRRPART once it is closed", ioctl(&disk, BLKRRPART, 0))
}

struct Mounted(&'static str);

impl Mounted {
    fn at(source: &str, target: &'static str) -> Result<Self, String> {
        // SAFETY: there is no data argument.
        let result = unsafe { sysfs::mount(source, target, "breenfs", 0, std::ptr::null()) };
        result.map(|_| Self(target)).map_err(|error| format!("mount {source}: {error}"))
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        let _ = sysfs::umount2(self.0, 0);
    }
}

/// A mount and an open for writing keep each other off a partition, and not off
/// one beside it. The whole disk opens beside both, and takes no write to what is
/// mounted.
fn mounts(path: &str) -> Checked {
    const TARGET: &str = "/tmp/disk-write-test";
    let (plain, volume) = (format!("{path}p1"), format!("{path}p2"));
    ok("mkdir", fs::create_dir_all(TARGET))?;

    {
        let _writer = ok("open the volume for writing", writing(&volume))?;
        let error = Mounted::at(&volume, TARGET).err().ok_or("mounted while open for writing")?;
        want(error.contains("EBUSY") || error.contains("busy"), &error)?;
    }

    // An O_PATH handle on a writer names its node, and is not itself a writer.
    let writer = ok("open the volume for writing", writing(&volume))?;
    let held = format!("/proc/self/fd/{}", writer.as_raw_fd());
    let handle = ok("open a held partition with O_PATH", OpenOptions::new().read(true).custom_flags(O_PATH).open(held))?;
    let numbers = |file: &File| ok("fstat", file.metadata()).map(|meta| (meta.mode(), meta.rdev()));
    want(numbers(&handle)? == numbers(&writer)?, "the handle's node")?;
    drop(writer);

    let whole = ok("open the disk for writing", writing(path))?;
    let neighbour = ok("open the neighbour for writing", writing(&plain))?;
    let mounted = Mounted::at(&volume, TARGET)?;
    drop(handle);
    drop(neighbour);
    ok("write a file on the volume", fs::write(format!("{TARGET}/file"), b"mounted"))?;
    refused("open the mounted partition for writing", writing(&volume), EBUSY)?;
    let (first, end) = (u64::from(VOLUME.0) * SECTOR, u64::from(VOLUME.0 + VOLUME.1) * SECTOR);
    for (at, len) in [(first, 1), (first - 1, 2), (end - 1, 1), (first + 8 * SECTOR, 4096)] {
        refused("write to the mounted partition through its disk", whole.write_at(&vec![0; len], at), EBUSY)?;
    }
    ok("write right before the mounted partition", whole.write_all_at(&[9; SECTOR as usize], first - SECTOR))?;
    ok("write right behind the mounted partition", whole.write_all_at(&[9; SECTOR as usize], end))?;
    drop(whole);
    let neighbour = ok("open its neighbour for writing", writing(&plain))?;
    ok("write to its neighbour", neighbour.write_all_at(&[8; SECTOR as usize], 0))?;
    ok("fsync its neighbour", neighbour.sync_all())?;
    drop(neighbour);
    let disk = ok("open its disk for reading", reading(path))?;
    drop(ok("open the mounted partition for reading", reading(&volume))?);
    refused("BLKRRPART while a partition is mounted", ioctl(&disk, BLKRRPART, 0), EBUSY)?;
    drop(mounted);

    ok("BLKRRPART after the unmount", ioctl(&disk, BLKRRPART, 0))?;
    drop(ok("open the disk for writing after the unmount", writing(path))?);
    let _mounted = Mounted::at(&volume, TARGET)?;
    want(ok("read the file again", fs::read(format!("{TARGET}/file")))? == b"mounted", "the file after a remount")
}

/// writev or readv of two buffers, at the position.
fn vectors(file: &File, call: u64, buffers: [&mut [u8]; 2]) -> Result<u64, Error> {
    let vectors = buffers.map(|buffer| [buffer.as_mut_ptr() as u64, buffer.len() as u64]);
    // SAFETY: the vectors describe two live buffers, and both calls keep to them.
    let result = unsafe { raw::syscall3(call, file.as_raw_fd() as u64, vectors.as_ptr() as u64, 2) } as i64;
    if result < 0 { Err(Error::from_raw_os_error(-result as i32)) } else { Ok(result as u64) }
}

/// Fields 1, 5, 7, and 16 count reads, writes, sectors written, and flushes. A
/// vector of buffers is one request.
fn statistics(path: &str) -> Checked {
    let name = path.trim_start_matches("/dev/");
    let fields = || -> Result<Vec<u64>, String> {
        let text = ok("read /proc/diskstats", fs::read_to_string("/proc/diskstats"))?;
        let row = text.lines().find(|row| row.split_whitespace().nth(2) == Some(name)).ok_or("no /proc/diskstats line")?;
        Ok(row.split_whitespace().skip(3).filter_map(|field| field.parse().ok()).collect())
    };
    let before = fields()?;
    let disk = ok("open the disk for writing", writing(path))?;
    ok("write", disk.write_all_at(&[1; 8 * SECTOR as usize], 128 * SECTOR))?;
    ok("fsync", disk.sync_all())?;
    let after = fields()?;
    let grew = |field: usize| after[field - 1] - before[field - 1];
    want(grew(5) == 1 && grew(7) == 8 && grew(16) == 1 && after[8] == 0, &format!("{before:?}, then {after:?}"))?;

    let mut disk = disk;
    let (mut one, mut two) = ([2u8; 3 * SECTOR as usize], [3u8; 5 * SECTOR as usize]);
    ok("lseek", disk.seek(SeekFrom::Start(128 * SECTOR)))?;
    want(ok("writev", vectors(&disk, nr::WRITEV, [&mut one, &mut two]))? == 8 * SECTOR, "writev was short")?;
    want(ok("lseek", disk.stream_position())? == 136 * SECTOR, "the position after writev")?;
    ok("lseek", disk.seek(SeekFrom::Start(128 * SECTOR)))?;
    (one, two) = ([0; 3 * SECTOR as usize], [0; 5 * SECTOR as usize]);
    want(ok("readv", vectors(&disk, nr::READV, [&mut one, &mut two]))? == 8 * SECTOR, "readv was short")?;
    want(ok("lseek", disk.stream_position())? == 136 * SECTOR, "the position after readv")?;
    want(one.iter().all(|&byte| byte == 2) && two.iter().all(|&byte| byte == 3), "the bytes readv gave")?;
    let last = fields()?;
    let grew = |field: usize| last[field - 1] - after[field - 1];
    want(grew(5) == 1 && grew(1) == 1, &format!("vectors: {after:?}, then {last:?}"))
}

fn main() {
    let checks: [(&str, fn(&str) -> Checked); 5] = [
        ("bytes-and-ends", bytes_and_ends),
        ("read-only", read_only),
        ("partitions", partitions),
        ("mounts", mounts),
        ("statistics", statistics),
    ];
    let path = match scratch() {
        Ok(path) => path,
        Err(error) => {
            println!("DISK-WRITE FAIL scratch: {error}");
            std::process::exit(1);
        }
    };
    println!("DISK-WRITE scratch {path}");
    let mut failed = 0;
    for (name, check) in checks {
        match check(&path) {
            Ok(()) => println!("DISK-WRITE PASS {name}"),
            Err(error) => {
                failed += 1;
                println!("DISK-WRITE FAIL {name}: {error}");
            }
        }
    }
    println!("DISK-WRITE DONE {} passed, {failed} failed", checks.len() - failed);
    std::process::exit(i32::from(failed != 0));
}
