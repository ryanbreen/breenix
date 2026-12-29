//! loop(4)'s requests and structures, and what a loop device accepts of them
//! (docs/devices/loop-devices.md).
//!
//! loop(4) names each request and gives both structures. The rust-lang libc
//! crate (0.2.192) does not bind them, so the request numbers and flag values
//! are interface facts from the published ABI header linux/loop.h.
//!
//! Pure: tools/loop-host-tests compiles this file.

use crate::syscall::errno::EINVAL;

// On an open loop device.
pub const LOOP_SET_FD: u64 = 0x4C00;
pub const LOOP_CLR_FD: u64 = 0x4C01;
pub const LOOP_SET_STATUS: u64 = 0x4C02;
pub const LOOP_GET_STATUS: u64 = 0x4C03;
pub const LOOP_SET_STATUS64: u64 = 0x4C04;
pub const LOOP_GET_STATUS64: u64 = 0x4C05;
pub const LOOP_CHANGE_FD: u64 = 0x4C06;
pub const LOOP_SET_CAPACITY: u64 = 0x4C07;
pub const LOOP_SET_DIRECT_IO: u64 = 0x4C08;
pub const LOOP_SET_BLOCK_SIZE: u64 = 0x4C09;
pub const LOOP_CONFIGURE: u64 = 0x4C0A;
// On /dev/loop-control.
pub const LOOP_CTL_ADD: u64 = 0x4C80;
pub const LOOP_CTL_REMOVE: u64 = 0x4C81;
pub const LOOP_CTL_GET_FREE: u64 = 0x4C82;

pub const LO_FLAGS_READ_ONLY: u32 = 1;
pub const LO_FLAGS_AUTOCLEAR: u32 = 4;
pub const LO_FLAGS_PARTSCAN: u32 = 8;
pub const LO_FLAGS_DIRECT_IO: u32 = 16;
/// The flags a device can have. The other one is a stub: its I/O goes through
/// the file's page cache.
const SUPPORTED: u32 = LO_FLAGS_READ_ONLY | LO_FLAGS_AUTOCLEAR | LO_FLAGS_PARTSCAN;

const NAME: usize = 64; // LO_NAME_SIZE
const KEY: usize = 32; // LO_KEY_SIZE
const DEFAULT_BLOCK: u32 = 512;

/// `struct loop_info64`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Info64 {
    pub device: u64,
    pub inode: u64,
    pub rdevice: u64,
    pub offset: u64,
    pub size_limit: u64,
    pub number: u32,
    pub encrypt_type: u32,
    pub encrypt_key_size: u32,
    pub flags: u32,
    pub file_name: [u8; NAME],
    pub crypt_name: [u8; NAME],
    pub encrypt_key: [u8; KEY],
    pub init: [u64; 2],
}

impl Info64 {
    pub const EMPTY: Self = Self {
        device: 0,
        inode: 0,
        rdevice: 0,
        offset: 0,
        size_limit: 0,
        number: 0,
        encrypt_type: 0,
        encrypt_key_size: 0,
        flags: 0,
        file_name: [0; NAME],
        crypt_name: [0; NAME],
        encrypt_key: [0; KEY],
        init: [0; 2],
    };
}

/// `struct loop_config`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub fd: u32,
    pub block_size: u32,
    pub info: Info64,
    pub reserved: [u64; 8],
}

/// What a caller chooses about an attached device.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub offset: u64,
    /// Bytes from `offset`; 0 is the rest of the file.
    pub size_limit: u64,
    pub block_size: u32,
    pub read_only: bool,
    pub autoclear: bool,
    /// The device's partition table is read (losetup(8), --partscan).
    pub scan: bool,
    pub name: [u8; NAME],
}

impl Settings {
    /// LOOP_SET_FD's: the whole file.
    pub const NEW: Self = Self {
        offset: 0,
        size_limit: 0,
        block_size: DEFAULT_BLOCK,
        read_only: false,
        autoclear: false,
        scan: false,
        name: [0; NAME],
    };

    /// LOOP_CONFIGURE's, for a descriptor that is `writable` or not. A block
    /// size of 0 is the default.
    pub fn configured(config: &Config, writable: bool) -> Result<Self, i32> {
        if config.info.flags & !SUPPORTED != 0 || config.reserved != [0; 8] {
            return Err(EINVAL);
        }
        let block = match config.block_size {
            0 => DEFAULT_BLOCK,
            size => block_size(u64::from(size))?,
        };
        let read_only = !writable || config.info.flags & LO_FLAGS_READ_ONLY != 0;
        Self { block_size: block, read_only, ..Self::NEW }.changed(&config.info)
    }

    /// LOOP_SET_STATUS64's. Of the flags it changes AUTOCLEAR and PARTSCAN; a
    /// caller may pass back the other GET_STATUS64 gave it. It may not ask for
    /// what a device cannot have (`SUPPORTED`).
    pub fn changed(&self, info: &Info64) -> Result<Self, i32> {
        // LO_CRYPT_NONE is 0. losetup(8): "Cryptoloop is no longer supported".
        if info.flags & LO_FLAGS_DIRECT_IO != 0 || info.encrypt_type != 0 || info.encrypt_key_size != 0 {
            return Err(EINVAL);
        }
        // A file has no byte past lseek(2)'s off_t.
        if info.offset > i64::MAX as u64 {
            return Err(EINVAL);
        }
        let mut name = info.file_name;
        name[NAME - 1] = 0;
        Ok(Self {
            offset: info.offset,
            size_limit: info.size_limit,
            autoclear: info.flags & LO_FLAGS_AUTOCLEAR != 0,
            scan: info.flags & LO_FLAGS_PARTSCAN != 0,
            name,
            ..*self
        })
    }

    /// LOOP_GET_STATUS64 of device `number`, whose file is `inode` on `device`.
    pub fn info(&self, number: u8, device: u64, inode: u64) -> Info64 {
        let flag = |set, flag| if set { flag } else { 0 };
        Info64 {
            device,
            inode,
            offset: self.offset,
            size_limit: self.size_limit,
            number: u32::from(number),
            flags: flag(self.read_only, LO_FLAGS_READ_ONLY)
                | flag(self.autoclear, LO_FLAGS_AUTOCLEAR)
                | flag(self.scan, LO_FLAGS_PARTSCAN),
            file_name: self.name,
            ..Info64::EMPTY
        }
    }

    /// The whole sectors of a file of `file` bytes the device covers.
    pub fn sectors(&self, file: u64) -> u64 {
        let bytes = file.saturating_sub(self.offset);
        let limit = if self.size_limit == 0 { u64::MAX } else { self.size_limit };
        bytes.min(limit) / u64::from(self.block_size)
    }
}

/// loop(4), LOOP_SET_BLOCK_SIZE: "a power of two in the range [512,pagesize]".
pub fn block_size(size: u64) -> Result<u32, i32> {
    match size {
        512 | 1024 | 2048 | 4096 => Ok(size as u32),
        _ => Err(EINVAL),
    }
}
