//! Loop device cases for the users suite (kernel wave 2 lane 2b, K40;
//! docs/devices/loop-devices.md).
//!
//! Sources: loop(4) and losetup(8); ioctl_list(2) for the BLK* requests. The
//! loop request numbers and flag values are interface facts from the published
//! ABI header linux/loop.h, which the rust-lang libc crate does not bind.
//!
//! Each case attaches only files it made, and gives back what it changed when
//! it ends, passing or failing: a mount is unmounted, a file detached, and a
//! device number it made removed. A device is also set to detach by itself
//! (LO_FLAGS_AUTOCLEAR), so a case the runner kills does not leave one attached.
use super::suite_mount::{mount, umount, Mounted};
use super::{
    as_user, close, cpath, ok, open, refused, sc, stat, statvfs_flags, try_open, want, Checked, Dir, A,
    EACCES, EPERM, O_CLOEXEC, O_RDONLY, O_RDWR, O_WRONLY,
};
use breenix_suite::suite::CaseResult;
use libbreenix::fs::MS_RDONLY;
use libbreenix::syscall::nr::{IOCTL, MMAP, MUNMAP};
use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::time::{Duration, Instant};

const EIO: i64 = 5;
const EBADF: i64 = 9;
const EBUSY: i64 = 16;
const EEXIST: i64 = 17;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ENOTTY: i64 = 25;
const EOPNOTSUPP: i64 = 95;
const ETXTBSY: i64 = 26;
const EROFS: i64 = 30;
const ENXIO: i64 = 6;

pub(super) const LOOP_SET_FD: u64 = 0x4c00;
pub(super) const LOOP_CLR_FD: u64 = 0x4c01;
const LOOP_SET_STATUS: u64 = 0x4c02;
const LOOP_GET_STATUS: u64 = 0x4c03;
pub(super) const LOOP_SET_STATUS64: u64 = 0x4c04;
const LOOP_GET_STATUS64: u64 = 0x4c05;
const LOOP_CHANGE_FD: u64 = 0x4c06;
const LOOP_SET_CAPACITY: u64 = 0x4c07;
const LOOP_SET_DIRECT_IO: u64 = 0x4c08;
const LOOP_SET_BLOCK_SIZE: u64 = 0x4c09;
const LOOP_CONFIGURE: u64 = 0x4c0a;
const LOOP_CTL_ADD: u64 = 0x4c80;
const LOOP_CTL_REMOVE: u64 = 0x4c81;
const LOOP_CTL_GET_FREE: u64 = 0x4c82;
const READ_ONLY: u32 = 1;
const AUTOCLEAR: u32 = 4;
const PARTSCAN: u32 = 8;
const DIRECT_IO: u32 = 16;

const FIFREEZE: u64 = 0xc004_5877;
const FITHAW: u64 = 0xc004_5878;

const BLKROGET: u64 = 0x125e;
const BLKSSZGET: u64 = 0x1268;
const BLKGETSIZE64: u64 = 0x8008_1272;

/// inode(7)'s S_IFMT and S_IFBLK.
const S_IFMT: u32 = 0o170000;
const S_IFBLK: u32 = 0o060000;

/// loop(4)'s `struct loop_info64`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Info {
    device: u64,
    inode: u64,
    rdevice: u64,
    pub(super) offset: u64,
    size_limit: u64,
    number: u32,
    encrypt_type: u32,
    encrypt_key_size: u32,
    flags: u32,
    file_name: [u8; 64],
    crypt_name: [u8; 64],
    encrypt_key: [u8; 32],
    init: [u64; 2],
}

/// loop(4)'s `struct loop_config`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Config {
    fd: u32,
    block_size: u32,
    info: Info,
    reserved: [u64; 8],
}

pub(super) const NOTHING: Info = Info {
    device: 0,
    inode: 0,
    rdevice: 0,
    offset: 0,
    size_limit: 0,
    number: 0,
    encrypt_type: 0,
    encrypt_key_size: 0,
    flags: 0,
    file_name: [0; 64],
    crypt_name: [0; 64],
    encrypt_key: [0; 32],
    init: [0; 2],
};

pub(super) fn request(fd: i64, request: u64, arg: u64) -> i64 {
    sc(IOCTL, &[fd as u64, request, arg])
}

fn answer<T: Default>(fd: i64, what: &str, number: u64) -> Result<T, String> {
    let mut value = T::default();
    ok(what, request(fd, number, &mut value as *mut T as u64))?;
    Ok(value)
}

fn status(fd: i64) -> Result<Info, i64> {
    let mut info = NOTHING;
    match request(fd, LOOP_GET_STATUS64, &mut info as *mut Info as u64) {
        0 => Ok(info),
        error => Err(error),
    }
}

pub(super) fn node(number: i64) -> String {
    format!("/dev/loop{number}")
}

fn control() -> Result<i64, String> {
    ok("open /dev/loop-control", open("/dev/loop-control", O_RDWR | O_CLOEXEC, 0))
}

/// Wait up to 3 s for `done`: the device's own thread detaches it after its
/// last close.
pub(super) fn soon(what: &str, mut done: impl FnMut() -> Result<bool, String>) -> Checked {
    let start = Instant::now();
    while !done()? {
        want(start.elapsed() < Duration::from_secs(3), format!("3 s later {what}"))?;
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn has_file(number: i64) -> Result<bool, String> {
    let fd = ok("open a loop device", open(&node(number), O_RDONLY | O_CLOEXEC, 0))?;
    let status = status(fd);
    close(fd);
    match status {
        Ok(_) => Ok(true),
        Err(error) => refused("the status of a device without a file", error, ENXIO).map(|()| false),
    }
}

/// LOOP_CTL_REMOVE, once the device has closed its last file.
fn remove(number: i64) -> Checked {
    let control = control()?;
    let removed = soon(&format!("{} is still busy", node(number)), || {
        match request(control, LOOP_CTL_REMOVE, number as u64) {
            removed if removed == number => Ok(true),
            error if error == -EBUSY => Ok(false),
            error => Err(format!("LOOP_CTL_REMOVE returned {error}")),
        }
    });
    close(control);
    removed
}

/// A device the case made and holds open for reading, since an open for writing
/// would keep a mount away. The number goes away again with it.
pub(super) struct Loop {
    pub(super) number: i64,
    pub(super) fd: i64,
    /// The device has a file this case gave it. Another program can attach to
    /// a number it did not make, so without this the file could be that one's.
    attached: Cell<bool>,
}

impl Loop {
    pub(super) fn new() -> Result<Self, String> {
        let control = control()?;
        let added = (0..256).map(|number| request(control, LOOP_CTL_ADD, number)).find(|added| *added != -EEXIST);
        close(control);
        let number = ok("LOOP_CTL_ADD", added.ok_or("there are 256 loop devices already")?)?;
        let mut device = Self { number, fd: -1, attached: Cell::new(false) };
        device.fd = ok("open a loop device", open(&node(number), O_RDONLY | O_CLOEXEC, 0))?;
        Ok(device)
    }

    /// LOOP_CONFIGURE with `file` open for writing, or for reading alone.
    pub(super) fn configure(&self, file: &str, write: bool, block_size: u32, info: Info) -> i64 {
        let fd = open(file, if write { O_RDWR } else { O_RDONLY } | O_CLOEXEC, 0);
        if fd < 0 {
            return fd;
        }
        let info = Info { flags: info.flags | AUTOCLEAR, ..info };
        let config = Config { fd: fd as u32, block_size, info, reserved: [0; 8] };
        let result = request(self.fd, LOOP_CONFIGURE, &config as *const Config as u64);
        self.attached.set(self.attached.get() || result == 0);
        close(fd);
        result
    }

    pub(super) fn attach(&self, file: &str) -> Checked {
        ok("LOOP_CONFIGURE", self.configure(file, true, 0, NOTHING)).map(|_| ())
    }

    /// Detach the file, which is gone from the device when the request returns.
    pub(super) fn detach(&self) -> Checked {
        let detached = request(self.fd, LOOP_CLR_FD, 0);
        // EIO is a failed sync of a file that is detached even so.
        self.attached.set(self.attached.get() && detached != 0 && detached != -EIO);
        ok("LOOP_CLR_FD", detached)?;
        refused("the status of a detached device", status(self.fd).map_or_else(|error| error, |_| 0), ENXIO)
    }

    pub(super) fn data(&self, write: bool) -> Result<File, String> {
        OpenOptions::new()
            .read(true)
            .write(write)
            .open(node(self.number))
            .map_err(|e| format!("opening the loop device's data: {e}"))
    }
}

impl Drop for Loop {
    fn drop(&mut self) {
        if self.attached.get() {
            request(self.fd, LOOP_CLR_FD, 0);
        }
        close(self.fd);
        // A case that reaches this by passing has no file left to close, and
        // one that fails has its own message.
        let _ = remove(self.number);
    }
}

pub(super) fn text<T>(what: &str, result: std::io::Result<T>) -> Result<T, String> {
    result.map_err(|e| format!("{what}: {e}"))
}

fn read_at(file: &mut File, offset: u64, length: usize) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0; length];
    text("seek", file.seek(SeekFrom::Start(offset)))?;
    text("read", file.read_exact(&mut bytes))?;
    Ok(bytes)
}

pub(super) fn write_at(file: &mut File, offset: u64, bytes: &[u8]) -> Checked {
    text("seek", file.seek(SeekFrom::Start(offset)))?;
    text("write", file.write_all(bytes))
}

/// `length` bytes that differ from one block to the next, and between seeds.
fn pattern(seed: u32, length: usize) -> Vec<u8> {
    (0..length as u32 / 4).flat_map(|at| (at.wrapping_mul(0x9e37_79b1) ^ seed).to_le_bytes()).collect()
}

/// A device's life: its number, its node, who may ask, and what each refusal
/// answers.
pub(super) fn control_requests() -> CaseResult {
    let dir = Dir::new("loop-control", 0o755, 0, 0)?;
    // Sectors 4 to 11 are partition 1 of a table for BIOS.
    let mut disk = [0; 8192];
    disk[446..462].copy_from_slice(&[0, 0, 0, 0, 0x83, 0, 0, 0, 4, 0, 0, 0, 8, 0, 0, 0]);
    disk[510..512].copy_from_slice(&[0x55, 0xaa]);
    let file = dir.file("f", 0, 0, 0o600, &disk)?;
    let device = Loop::new()?;
    let number = device.number;

    let shown = stat(&node(number))?;
    want(shown.st_mode & S_IFMT == S_IFBLK, format!("{} has mode {:o}", node(number), shown.st_mode))?;
    // makedev(3): major 7 (losetup(8)'s and the kernel's devices list), minor N.
    want(shown.st_rdev == 7 << 8 | number as u64, format!("{} has rdev {:#x}", node(number), shown.st_rdev))?;
    as_user(A, || {
        refused("open /dev/loop-control as a user", try_open("/dev/loop-control", O_RDONLY), EACCES)?;
        refused("open a loop device as a user", try_open(&node(number), O_RDONLY), EACCES)
    })?;

    let control = control()?;
    let checks = (|| -> Checked {
        let ask = |ask, number: i64| request(control, ask, number as u64);
        refused("LOOP_CTL_ADD of a device there is", ask(LOOP_CTL_ADD, number), EEXIST)?;
        refused("LOOP_CTL_ADD of number 256", ask(LOOP_CTL_ADD, 256), EINVAL)?;
        refused("LOOP_CTL_REMOVE of an open device", ask(LOOP_CTL_REMOVE, number), EBUSY)?;
        refused("an unknown request on loop-control", ask(LOOP_CLR_FD, 0), ENOTTY)?;
        // `device` is free, so the answer is a device that exists.
        let free = ok("LOOP_CTL_GET_FREE", ask(LOOP_CTL_GET_FREE, 0))?;
        want(free <= number, format!("LOOP_CTL_GET_FREE answered {free} with {number} free"))?;
        stat(&node(free))?;
        let absent = (0..256).rev().find(|number| stat(&node(*number)).is_err());
        if let Some(absent) = absent {
            refused("LOOP_CTL_REMOVE of a device there is not", ask(LOOP_CTL_REMOVE, absent), ENODEV)?;
            want(ask(LOOP_CTL_ADD, absent) == absent, "LOOP_CTL_ADD did not answer with the number")?;
            let added = stat(&node(absent)).map(|_| ());
            want(ask(LOOP_CTL_REMOVE, absent) == absent, "LOOP_CTL_REMOVE did not answer with the number")?;
            added?;
            want(stat(&node(absent)).is_err(), "a removed device still has a node")?;
        }

        // Without a file. Not LOOP_CLR_FD, which would detach the file of a
        // program that took the number; the host tests ask it.
        for (name, ask) in [
            ("LOOP_SET_CAPACITY", LOOP_SET_CAPACITY),
            ("LOOP_SET_DIRECT_IO", LOOP_SET_DIRECT_IO),
        ] {
            refused(&format!("{name} without a file"), request(device.fd, ask, 0), ENXIO)?;
        }
        refused("the status without a file", status(device.fd).map_or_else(|error| error, |_| 0), ENXIO)?;
        refused("attach a descriptor that is not open", request(device.fd, LOOP_SET_FD, 1 << 20), EBADF)?;
        refused("attach a directory", device.configure(&dir.path, false, 0, NOTHING), EINVAL)?;
        refused("attach with blocks of 3000", device.configure(&file, true, 3000, NOTHING), EINVAL)?;

        device.attach(&file)?;
        refused("attach a second file", device.configure(&file, true, 0, NOTHING), EBUSY)?;

        let info = status(device.fd).map_err(|error| format!("the status returned {error}"))?;
        let mut flagged = Info { flags: info.flags | PARTSCAN, ..info };
        let at = |info: &mut Info| info as *mut Info as u64;
        let partition = format!("{}p1", node(number));
        want(stat(&partition).is_err(), "a partition has a node before a scan")?;
        ok("a partition scan", request(device.fd, LOOP_SET_STATUS64, at(&mut flagged)))?;
        want(stat(&partition)?.st_mode & S_IFMT == S_IFBLK, "the partition is no block device")?;

        // What Breenix does not have.
        flagged = Info { flags: info.flags | DIRECT_IO, ..info };
        refused("direct I/O", request(device.fd, LOOP_SET_STATUS64, at(&mut flagged)), EINVAL)?;
        flagged = Info { encrypt_type: 18, ..info };
        refused("encryption", request(device.fd, LOOP_SET_STATUS64, at(&mut flagged)), EINVAL)?;
        flagged = Info { encrypt_key_size: 16, ..info };
        refused("an encryption key", request(device.fd, LOOP_SET_STATUS64, at(&mut flagged)), EINVAL)?;
        refused("LOOP_SET_DIRECT_IO", request(device.fd, LOOP_SET_DIRECT_IO, 1), EINVAL)?;
        ok("LOOP_SET_DIRECT_IO off", request(device.fd, LOOP_SET_DIRECT_IO, 0))?;
        for (name, ask) in [
            ("LOOP_CHANGE_FD", LOOP_CHANGE_FD),
            ("LOOP_SET_STATUS", LOOP_SET_STATUS),
            ("LOOP_GET_STATUS", LOOP_GET_STATUS),
        ] {
            refused(name, request(device.fd, ask, at(&mut flagged)), ENOTTY)?;
        }

        // A user who was handed root's descriptors still may not ask.
        let user = as_user(A, || {
            for ask in [LOOP_CTL_GET_FREE, LOOP_CTL_ADD, LOOP_CTL_REMOVE] {
                refused(&format!("a user's request {ask:#x}"), request(control, ask, 255), EPERM)?;
            }
            for ask in LOOP_SET_FD..=LOOP_CONFIGURE {
                refused(&format!("a user's request {ask:#x}"), request(device.fd, ask, 0), EPERM)?;
            }
            Ok(())
        });
        user.map_err(super::suite_devtime_needs::message)?;
        want(status(device.fd).is_ok(), "a user's requests detached the file")?;
        device.detach()?;
        want(stat(&partition).is_err(), "a detached device still has a partition")?;
        refused("configure with direct I/O", device.configure(&file, true, 0, Info { flags: DIRECT_IO, ..NOTHING }), EINVAL)?;
        ok("configure with a partition scan", device.configure(&file, true, 0, Info { flags: PARTSCAN, ..NOTHING }))?;
        stat(&partition)?;
        device.detach()
    })();
    close(control);
    checks.map_err(Into::into)
}

/// Reads and writes of the node are the file's bytes, within the offset, the
/// limit, and the mode it was attached with.
pub(super) fn file_window() -> CaseResult {
    const BLOCK: u64 = 4096;
    let dir = Dir::new("loop-file", 0o755, 0, 0)?;
    let original = pattern(1, 16 * BLOCK as usize);
    let file = dir.path("f");
    text("create", std::fs::write(&file, &original))?;
    let device = Loop::new()?;

    let mut name = [0; 64];
    name[..4].copy_from_slice(b"file");
    let info = Info { offset: 2 * BLOCK, size_limit: 4 * BLOCK, file_name: name, ..NOTHING };
    ok("LOOP_CONFIGURE", device.configure(&file, true, BLOCK as u32, info))?;
    let shown = status(device.fd).map_err(|error| format!("the status returned {error}"))?;
    let backing = stat(&file)?;
    want(
        (shown.offset, shown.size_limit, shown.number, shown.file_name)
            == (2 * BLOCK, 4 * BLOCK, device.number as u32, name)
            && (shown.device, shown.inode) == (backing.st_dev, backing.st_ino)
            && shown.flags == AUTOCLEAR,
        "LOOP_GET_STATUS64 does not give back what LOOP_CONFIGURE set",
    )?;
    want(answer::<u64>(device.fd, "BLKGETSIZE64", BLKGETSIZE64)? == 4 * BLOCK, "the limit is not the size")?;
    want(answer::<i32>(device.fd, "BLKSSZGET", BLKSSZGET)? == BLOCK as i32, "the block size is not 4096")?;

    let patch = pattern(2, BLOCK as usize + 100);
    {
        let mut data = device.data(true)?;
        let seen = read_at(&mut data, 0, 4 * BLOCK as usize)?;
        want(seen == original[2 * BLOCK as usize..6 * BLOCK as usize], "the node does not read the file's bytes")?;
        text("seek", data.seek(SeekFrom::Start(4 * BLOCK)))?;
        want(text("read at the end", data.read(&mut [0; 16]))? == 0, "the node reads past its limit")?;
        // From inside one block to inside the next.
        write_at(&mut data, BLOCK + 50, &patch)?;
        text("fsync", data.sync_all())?;
    }
    refused("LOOP_SET_BLOCK_SIZE of 3000", request(device.fd, LOOP_SET_BLOCK_SIZE, 3000), EINVAL)?;
    device.detach()?;
    let mut wanted = original.clone();
    let at = 3 * BLOCK as usize + 50;
    wanted[at..at + patch.len()].copy_from_slice(&patch);
    want(text("read", std::fs::read(&file))? == wanted, "the file does not hold what the node was given")?;

    // The same number again, with the whole file: no block is remembered. It
    // is read-only, so that the file can grow under it.
    ok("LOOP_CONFIGURE", device.configure(&file, false, 0, NOTHING))?;
    want(read_at(&mut device.data(false)?, 0, wanted.len())? == wanted, "the node reads another attachment's blocks")?;
    let grown = text("open", OpenOptions::new().write(true).open(&file))?;
    text("grow", grown.set_len(32 * BLOCK))?;
    want(answer::<u64>(device.fd, "BLKGETSIZE64", BLKGETSIZE64)? == 16 * BLOCK, "the device grew by itself")?;
    ok("LOOP_SET_CAPACITY", request(device.fd, LOOP_SET_CAPACITY, 0))?;
    want(answer::<u64>(device.fd, "BLKGETSIZE64", BLKGETSIZE64)? == 32 * BLOCK, "LOOP_SET_CAPACITY kept the size")?;
    ok("LOOP_SET_BLOCK_SIZE", request(device.fd, LOOP_SET_BLOCK_SIZE, 1024))?;
    want(answer::<i32>(device.fd, "BLKSSZGET", BLKSSZGET)? == 1024, "the block size is not 1024")?;
    device.detach()?;

    // Read-only by the descriptor, and by the flag.
    for (write, flags) in [(false, 0), (true, READ_ONLY)] {
        ok("LOOP_CONFIGURE", device.configure(&file, write, 0, Info { flags, ..NOTHING }))?;
        let shown = status(device.fd).map_err(|error| format!("the status returned {error}"))?;
        want(shown.flags & READ_ONLY != 0, "a read-only device's status does not say so")?;
        want(answer::<i32>(device.fd, "BLKROGET", BLKROGET)? == 1, "BLKROGET says the device can be written")?;
        refused("open a read-only device for writing", try_open(&node(device.number), O_WRONLY), EROFS)?;
        device.detach()?;
    }

    // Detached with a second open: at the last close, and by LOOP_SET_FD's
    // default otherwise not at all.
    let fd = ok("open the file", open(&file, O_RDWR | O_CLOEXEC, 0))?;
    let set = request(device.fd, LOOP_SET_FD, fd as u64);
    device.attached.set(set == 0);
    close(fd);
    ok("LOOP_SET_FD", set)?;
    let second = ok("open a loop device", open(&node(device.number), O_RDONLY | O_CLOEXEC, 0))?;
    let lazy = (|| -> Checked {
        ok("LOOP_CLR_FD with a second open", request(device.fd, LOOP_CLR_FD, 0))?;
        let shown = status(device.fd).map_err(|error| format!("the status returned {error}"))?;
        want(shown.flags & AUTOCLEAR != 0, "a device to be detached at the last close does not say so")
    })();
    close(second);
    lazy?;
    want(status(device.fd).is_ok(), "the file went while the device was open")?;
    let number = device.number;
    // `device` closes: hold the number by hand so the case can look again.
    let device = std::mem::ManuallyDrop::new(device);
    close(device.fd);
    let gone = soon("the file is still attached after the last close", || has_file(number).map(|has| !has));
    gone.and(remove(number)).map_err(Into::into)
}

/// A fresh 64 MiB BreenFS volume without its runs of zeros, as (offset, length, bytes)
/// with 32-bit little-endian numbers; the document says how it was made.
const VOLUME: &[u8] = include_bytes!("suite_loop_needs/volume.pack");
const VOLUME_BYTES: u64 = 64 << 20;
/// What statfs(2) answers for BreenFS, as in `root_expectations.rs`.
const BREENFS_MAGIC: u64 = u64::from_le_bytes(*b"BREENFSS");

/// Write the volume as a sparse file.
pub(super) fn make_volume(path: &str) -> Checked {
    let mut file = text("create the volume", File::create(path))?;
    text("size the volume", file.set_len(VOLUME_BYTES))?;
    let mut left = VOLUME;
    while let Some((head, rest)) = left.split_first_chunk::<8>() {
        let number = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        let (bytes, rest) = rest.split_at(number(4) as usize);
        write_at(&mut file, u64::from(number(0)), bytes)?;
        left = rest;
    }
    text("sync the volume", file.sync_all())
}

/// statfs(2)'s f_type: which kind of filesystem holds `path`.
fn filesystem_type(path: &str) -> Result<u64, String> {
    let path = cpath(path);
    let mut buf = [0u64; 16];
    ok("statfs", sc(super::nr::STATFS, &[path.as_ptr() as u64, buf.as_mut_ptr() as u64]))?;
    Ok(buf[0])
}

/// While a device can write `image`, other writers are refused.
fn others_may_not_write(image: &str) -> Checked {
    let errno = |result: std::io::Result<()>| match result {
        Ok(()) => 0,
        Err(error) => -i64::from(error.raw_os_error().unwrap_or(0)),
    };
    let mut file = text("open the image", OpenOptions::new().read(true).write(true).open(image))?;
    refused("write to an attached file", errno(file.write_all(&[0xff; 512])), ETXTBSY)?;
    refused("truncate an attached file", errno(file.set_len(0)), ETXTBSY)?;
    // mmap(2): PROT_READ | PROT_WRITE, and MAP_SHARED.
    let fd = std::os::fd::AsRawFd::as_raw_fd(&file) as u64;
    let mapped = sc(MMAP, &[0, 4096, 3, 1, fd, 0]);
    if mapped > 0 {
        sc(MUNMAP, &[mapped as u64, 4096]);
    }
    refused("map an attached file to write it", mapped, ETXTBSY)
}

/// The same image through a second device is not mounted beside the first.
fn not_mounted_twice(image: &str, at: &str) -> Checked {
    let second = Loop::new()?;
    second.attach(image)?;
    let mounted = mount(&node(second.number), at, "breenfs", 0, "");
    if mounted == 0 {
        umount(at, 0);
    }
    refused("mount an image that is mounted already", mounted, EBUSY)?;
    second.detach()
}

/// Map the first page of `path` to read and write it, MAP_SHARED, and close the file.
fn map_page(path: &str) -> Result<u64, String> {
    let file = text("open", OpenOptions::new().read(true).write(true).open(path))?;
    let fd = std::os::fd::AsRawFd::as_raw_fd(&file) as u64;
    ok("map a file of the volume", sc(MMAP, &[0, 4096, 3, 1, fd, 0])).map(|at| at as u64)
}

/// umount(2) is EBUSY for a volume that a mapping, a working directory, or an open file
/// is on. The mapping's last store, after that, puts `last` in `file`'s first byte, and a
/// frozen volume (fsfreeze(8)) is still frozen.
fn busy_while_in_use(at: &str, file: &str, last: u8) -> Checked {
    let mapped = map_page(file)?;
    let busy = refused("unmount a volume with a mapped file", umount(at, 0), EBUSY);
    // SAFETY: the page was mapped above, and nothing else uses it.
    unsafe { (mapped as *mut u8).write_volatile(last) };
    ok("munmap", sc(MUNMAP, &[mapped, 4096]))?;
    busy?;

    let before = text("working directory", std::env::current_dir())?;
    text("chdir", std::env::set_current_dir(at))?;
    let busy = refused("unmount a working directory's volume", umount(at, 0), EBUSY);
    text("chdir", std::env::set_current_dir(before))?;
    busy?;

    let open = ok("open the volume", open(at, O_RDONLY | O_CLOEXEC, 0))?;
    let frozen = ok("FIFREEZE", request(open, FIFREEZE, 0));
    let busy = refused("unmount a frozen volume with an open file", umount(at, 0), EBUSY);
    let thawed = ok("FITHAW after a refused unmount", request(open, FITHAW, 0));
    close(open);
    frozen.map(drop).and(busy).and(thawed.map(drop))?;
    // A socket's filesystem cannot freeze, as on Debian: AF_INET, SOCK_DGRAM.
    let socket = ok("socket", sc(libbreenix::syscall::nr::SOCKET, &[2, 2, 0]))?;
    let answers = [FIFREEZE, FITHAW].map(|what| request(socket, what, 0));
    close(socket);
    want(answers == [-EOPNOTSUPP, -EINVAL], format!("FIFREEZE and FITHAW on a socket answered {answers:?}"))
}

/// FIFREEZE and FITHAW (ioctl_list(2), fsfreeze(8)) through a FIFO and through a device's
/// name on the volume at `at` are the volume's, as on Debian. /dev/null's name is in
/// /dev, which cannot freeze.
fn frozen_through_any_name(at: &str) -> Checked {
    let (fifo, null) = (format!("{at}/fifo"), format!("{at}/null"));
    // S_IFIFO, and S_IFCHR of device 1, 3.
    ok("mkfifo", super::mknod(&fifo, 0o010600, 0))?;
    ok("mknod", super::mknod(&null, 0o020600, 0x103))?;
    let volume = ok("open the volume", open(at, O_RDONLY | O_CLOEXEC, 0))?;
    let answers = [&*fifo, &*null, "/dev/null"].map(|name| {
        // O_NONBLOCK.
        let file = open(name, O_RDWR | O_CLOEXEC | 0o4000, 0);
        let answers = [request(file, FIFREEZE, 0), request(volume, FIFREEZE, 0), request(file, FITHAW, 0)];
        request(volume, FITHAW, 0);
        close(file);
        answers
    });
    close(volume);
    want(answers == [[0, -EBUSY, 0], [0, -EBUSY, 0], [-EOPNOTSUPP, 0, -EINVAL]], format!("FIFREEZE of a FIFO, a device's name, and /dev/null, each before the volume's own and FITHAW: {answers:?}"))
}

/// `image_on_breenfs` in /home, or, where that is another filesystem (the test
/// root is ext2), in a volume mounted from a loop device there.
pub(super) fn mounted_image() -> CaseResult {
    let home = Dir::at(&format!("/home/users-{}-loop", super::pid()), 0o755, 0, 0)?;
    if filesystem_type(&home.path)? == BREENFS_MAGIC {
        return image_on_breenfs(&home).map_err(Into::into);
    }
    let (image, at) = (home.path("outer"), home.path("o"));
    make_volume(&image)?;
    ok("mkdir a mount point", super::mkdir(&at, 0o755))?;
    let device = Loop::new()?;
    device.attach(&image)?;
    let volume = Mounted::disk(&node(device.number), at, 0)?;
    // The directory goes before the volume it is on is unmounted.
    Dir::at(&volume.path("inner"), 0o755, 0, 0).and_then(|dir| image_on_breenfs(&dir))?;
    volume.unmount()?;
    device.detach().map_err(Into::into)
}

/// What is written through a mounted image is in it after an unmount, a
/// detach, and a new attach, and the device cannot be taken from the mount.
/// `dir` is on BreenFS, so this is BreenFS on BreenFS.
fn image_on_breenfs(dir: &Dir) -> Checked {
    const LARGE: usize = 3 << 20;
    want(filesystem_type(&dir.path)? == BREENFS_MAGIC, "the image is not on BreenFS")?;
    let (image, at) = (dir.path("image"), dir.path("m"));
    make_volume(&image)?;
    ok("mkdir a mount point", super::mkdir(&at, 0o755))?;
    let (mut large, small) = (pattern(3, LARGE), pattern(4, 5000));
    let device = Loop::new()?;
    let source = node(device.number);

    device.attach(&image)?;
    let volume = Mounted::disk(&source, at.clone(), 0)?;
    want(filesystem_type(&at)? == BREENFS_MAGIC, "the image's filesystem is not BreenFS")?;
    {
        let mut file = text("create", File::create(volume.path("large")))?;
        text("write", file.write_all(&large))?;
        text("fsync", file.sync_all())?;
    }
    let detached = request(device.fd, LOOP_CLR_FD, 0);
    refused("detach a mounted device", detached, EBUSY)?;
    let mut moved = Info { offset: 4096, ..status(device.fd).map_err(|error| format!("the status returned {error}"))? };
    let moved = request(device.fd, LOOP_SET_STATUS64, &mut moved as *mut Info as u64);
    refused("move a mounted device's blocks", moved, EBUSY)?;
    refused("open a mounted device for writing", try_open(&source, O_WRONLY), EBUSY)?;
    others_may_not_write(&image)?;
    let beside = dir.path("m2");
    ok("mkdir a mount point", super::mkdir(&beside, 0o755))?;
    not_mounted_twice(&image, &beside)?;
    // Without an fsync: the unmount is what writes it out.
    ok("mkdir on the volume", super::mkdir(&volume.path("d"), 0o750))?;
    text("write", std::fs::write(volume.path("d/small"), &small))?;
    busy_while_in_use(&at, &volume.path("large"), !large[0])?;
    frozen_through_any_name(&at)?;
    large[0] = !large[0];
    // A mapping that ended with its process does not keep the volume.
    super::as_account(None, || map_page(&volume.path("large")).map(drop)).map_err(|error| format!("{error:?}"))?;
    volume.unmount()?;
    device.detach()?;

    // Another number's worth of state is gone; the file has the volume.
    device.attach(&image)?;
    let volume = Mounted::disk(&source, at.clone(), MS_RDONLY)?;
    want(statvfs_flags(&at)? & 1 != 0, "a read-only mount does not say so")?;
    want(text("read", std::fs::read(volume.path("large")))? == large, "the synced file changed over a detach")?;
    want(text("read", std::fs::read(volume.path("d/small")))? == small, "the unsynced file changed over a detach")?;
    want(stat(&volume.path("d"))?.st_mode & 0o7777 == 0o750, "the directory's mode changed over a detach")?;
    volume.unmount()?;
    device.detach()?;
    let empty = mount(&source, &at, "breenfs", 0, "");
    if empty == 0 {
        umount(&at, 0);
    }
    refused("mount a device without a file", empty, ENXIO)?;

    // With autoclear, the mount is the device's last user.
    device.attach(&image)?;
    let volume = Mounted::disk(&source, at, 0)?;
    let (number, device) = (device.number, std::mem::ManuallyDrop::new(device));
    close(device.fd);
    let held = (|| -> Checked {
        std::thread::sleep(Duration::from_millis(50));
        want(has_file(number)?, "the file went while a filesystem was mounted from the device")?;
        want(text("read", std::fs::read(volume.path("d/small")))? == small, "the mount lost its device")?;
        // A freeze does not keep the volume.
        let open = ok("open the volume", open(&volume.path("d"), O_RDONLY | O_CLOEXEC, 0))?;
        let frozen = ok("FIFREEZE", request(open, FIFREEZE, 0));
        close(open);
        frozen.map(drop)
    })();
    let unmounted = volume.unmount();
    let gone = soon("the file is still attached after the unmount", || has_file(number).map(|has| !has));
    let removed = remove(number);
    held.and(unmounted).and(gone).and(removed)
}
