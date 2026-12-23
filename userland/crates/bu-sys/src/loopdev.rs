//! Loop devices, for losetup: the requests of loop(4) on /dev/loopN and
//! /dev/loop-control.
//!
//! loop(4) gives the records and the request names. The libc crate lacks the
//! request numbers, so they are the ones util-linux 2.41.5's losetup makes,
//! observed as a black box (`strace -X raw -e raw=ioctl losetup ...`). Hosts
//! without loop devices answer ENOTTY.
use crate::calls::ioctl;
use std::{
    fs::File,
    io,
    os::fd::{AsFd, AsRawFd},
};

const LOOP_CLR_FD: usize = 0x4c01;
const LOOP_GET_STATUS64: usize = 0x4c05;
const LOOP_SET_CAPACITY: usize = 0x4c07;
const LOOP_SET_DIRECT_IO: usize = 0x4c08;
const LOOP_SET_BLOCK_SIZE: usize = 0x4c09;
const LOOP_CONFIGURE: usize = 0x4c0a;
const LOOP_CTL_ADD: usize = 0x4c80;
const LOOP_CTL_GET_FREE: usize = 0x4c82;

pub const READ_ONLY: u32 = 1;
pub const AUTOCLEAR: u32 = 4;
pub const PARTSCAN: u32 = 8;
pub const DIRECT_IO: u32 = 16;

/// The libc crate's O_DIRECT, to open a backing file for direct I/O. Hosts
/// without loop devices open it as usual.
#[cfg(all(any(target_os = "linux", target_os = "breenix"), target_arch = "aarch64"))]
pub const OPEN_DIRECT: i32 = 0x1_0000;
#[cfg(all(any(target_os = "linux", target_os = "breenix"), target_arch = "x86_64"))]
pub const OPEN_DIRECT: i32 = 0x4000;
#[cfg(not(any(target_os = "linux", target_os = "breenix")))]
pub const OPEN_DIRECT: i32 = 0;

/// struct loop_info64: 232 bytes with no padding.
#[repr(C)]
#[derive(Clone, Copy)]
struct Record {
    device: u64,
    inode: u64,
    rdevice: u64,
    offset: u64,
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

const EMPTY: Record = Record {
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

/// What a loop device reports about its backing file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// The device that holds the backing file, as the kernel encodes it for
    /// stat(2).
    pub device: u64,
    pub inode: u64,
    pub offset: u64,
    pub size_limit: u64,
    pub flags: u32,
    /// The reference string, up to its first NUL.
    pub reference: Vec<u8>,
}

/// The status of a loop device: LOOP_GET_STATUS64. A device without a backing
/// file gets ENXIO.
pub fn status(device: &File) -> io::Result<Status> {
    let mut record = EMPTY;
    // SAFETY: the request writes one struct loop_info64 to the live record.
    unsafe { ioctl(device.as_fd(), LOOP_GET_STATUS64, &mut record as *mut Record as usize) }?;
    let end = record.file_name.iter().position(|&b| b == 0).unwrap_or(record.file_name.len());
    Ok(Status {
        device: record.device,
        inode: record.inode,
        offset: record.offset,
        size_limit: record.size_limit,
        flags: record.flags,
        reference: record.file_name[..end].to_vec(),
    })
}

/// How to attach a backing file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Setup {
    pub offset: u64,
    pub size_limit: u64,
    pub flags: u32,
    /// The logical sector size, or 0 for the kernel's choice.
    pub sector_size: u32,
    /// The reference string. The kernel keeps 63 bytes of it.
    pub reference: Vec<u8>,
}

/// Attach a backing file to a loop device: LOOP_CONFIGURE.
pub fn attach(device: &File, backing: &File, setup: &Setup) -> io::Result<()> {
    /// struct loop_config: 304 bytes with no padding.
    #[repr(C)]
    struct Config {
        fd: u32,
        block_size: u32,
        info: Record,
        reserved: [u64; 8],
    }
    let mut info = EMPTY;
    info.offset = setup.offset;
    info.size_limit = setup.size_limit;
    info.flags = setup.flags;
    // The last byte stays NUL.
    for (to, from) in info.file_name[..63].iter_mut().zip(&setup.reference) {
        *to = *from;
    }
    let config = Config {
        fd: backing.as_raw_fd() as u32,
        block_size: setup.sector_size,
        info,
        reserved: [0; 8],
    };
    // SAFETY: the request reads one live struct loop_config. The kernel takes
    // its own reference to the backing file.
    unsafe { ioctl(device.as_fd(), LOOP_CONFIGURE, &config as *const Config as usize) }.map(drop)
}

/// Detach the backing file: LOOP_CLR_FD. A device in use detaches when its
/// last user closes it.
pub fn detach(device: &File) -> io::Result<()> {
    // SAFETY: the request takes no argument.
    unsafe { ioctl(device.as_fd(), LOOP_CLR_FD, 0) }.map(drop)
}

/// Read the size of the backing file again: LOOP_SET_CAPACITY.
pub fn refresh_size(device: &File) -> io::Result<()> {
    // SAFETY: the request takes no argument.
    unsafe { ioctl(device.as_fd(), LOOP_SET_CAPACITY, 0) }.map(drop)
}

pub fn set_direct_io(device: &File, on: bool) -> io::Result<()> {
    // SAFETY: the request takes an integer.
    unsafe { ioctl(device.as_fd(), LOOP_SET_DIRECT_IO, on.into()) }.map(drop)
}

pub fn set_sector_size(device: &File, bytes: u64) -> io::Result<()> {
    // SAFETY: the request takes an integer, which the kernel checks.
    unsafe { ioctl(device.as_fd(), LOOP_SET_BLOCK_SIZE, bytes as usize) }.map(drop)
}

/// The number of an unused loop device, which the kernel makes if there is
/// none: LOOP_CTL_GET_FREE on /dev/loop-control.
pub fn free_device(control: &File) -> io::Result<u32> {
    // SAFETY: the request takes no argument and returns an integer.
    unsafe { ioctl(control.as_fd(), LOOP_CTL_GET_FREE, 0) }.map(|number| number as u32)
}

/// Make the loop device with this number: LOOP_CTL_ADD. One that exists gets
/// EEXIST.
pub fn add_device(control: &File, number: u32) -> io::Result<()> {
    // SAFETY: the request takes an integer.
    unsafe { ioctl(control.as_fd(), LOOP_CTL_ADD, number as usize) }.map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_not_a_loop_device() {
        assert_eq!(std::mem::size_of::<Record>(), 232);
        let null = File::open("/dev/null").unwrap();
        for error in [
            status(&null).unwrap_err(),
            attach(&null, &null, &Setup::default()).unwrap_err(),
            detach(&null).unwrap_err(),
            free_device(&null).unwrap_err(),
        ] {
            assert_eq!(error.raw_os_error(), Some(25));
        }
    }
}
