//! loop(4)'s structures and the rules for what a caller asks of a device.
use crate::block::loop_abi::*;
use crate::syscall::errno::{EINVAL, EPERM};
use core::mem::{offset_of, size_of};

/// The published ABI header numbers the device requests from 0x4C00 and the
/// control requests from 0x4C80.
#[test]
fn k40_request_numbers_and_structure_layouts() {
    let device = [
        LOOP_SET_FD, LOOP_CLR_FD, LOOP_SET_STATUS, LOOP_GET_STATUS, LOOP_SET_STATUS64, LOOP_GET_STATUS64,
        LOOP_CHANGE_FD, LOOP_SET_CAPACITY, LOOP_SET_DIRECT_IO, LOOP_SET_BLOCK_SIZE, LOOP_CONFIGURE,
    ];
    assert!(device.iter().copied().eq(0x4C00..=0x4C0A));
    assert_eq!([LOOP_CTL_ADD, LOOP_CTL_REMOVE, LOOP_CTL_GET_FREE], [0x4C80, 0x4C81, 0x4C82]);

    // struct loop_info64: five u64, four u32, 64 + 64 + 32 bytes, two u64.
    assert_eq!(size_of::<Info64>(), 5 * 8 + 4 * 4 + 64 + 64 + 32 + 2 * 8);
    assert_eq!(offset_of!(Info64, number), 40);
    assert_eq!(offset_of!(Info64, flags), 52);
    assert_eq!(offset_of!(Info64, file_name), 56);
    assert_eq!(offset_of!(Info64, encrypt_key), 184);
    // struct loop_config: two u32, the info, and eight reserved u64.
    assert_eq!(size_of::<Config>(), 8 + 232 + 64);
    assert_eq!(offset_of!(Config, info), 8);
}

fn config(change: impl FnOnce(&mut Config)) -> Config {
    let mut config = Config { fd: 3, block_size: 0, info: Info64::EMPTY, reserved: [0; 8] };
    change(&mut config);
    config
}

#[test]
fn k40_configure_accepts_only_what_the_device_does() {
    let settings = Settings::configured(&config(|c| {
        c.info.offset = 4096;
        c.info.size_limit = 65536;
        c.info.flags = LO_FLAGS_AUTOCLEAR;
        c.info.file_name[..5].copy_from_slice(b"image");
    }), true).unwrap();
    assert_eq!((settings.offset, settings.size_limit, settings.block_size), (4096, 65536, 512));
    assert!(settings.autoclear && !settings.read_only);

    // Read-only by request, or because the descriptor cannot write.
    let asked = Settings::configured(&config(|c| c.info.flags = LO_FLAGS_READ_ONLY), true).unwrap();
    let unwritable = Settings::configured(&config(|_| {}), false).unwrap();
    assert!(asked.read_only && unwritable.read_only);

    let refused: [(&str, fn(&mut Config)); 9] = [
        ("partition scan", |c| c.info.flags = LO_FLAGS_PARTSCAN),
        ("direct I/O", |c| c.info.flags = LO_FLAGS_DIRECT_IO),
        ("an unknown flag", |c| c.info.flags = 2),
        ("encryption", |c| c.info.encrypt_type = 1),
        ("a key", |c| c.info.encrypt_key_size = 1),
        ("a block size below 512", |c| c.block_size = 256),
        ("a block size that is not a power of two", |c| c.block_size = 1536),
        ("a reserved word", |c| c.reserved[7] = 1),
        ("an offset past every file", |c| c.info.offset = 1 << 63),
    ];
    for (what, change) in refused {
        assert_eq!(Settings::configured(&config(change), true).unwrap_err(), EINVAL, "{what}");
    }
}

/// loop(4): the block size is "a power of two in the range [512,pagesize]".
#[test]
fn k40_block_sizes_are_powers_of_two_from_512_to_a_page() {
    let accepted: Vec<u64> = (0..=8192).filter(|&size| block_size(size).is_ok()).collect();
    assert_eq!(accepted, [512, 1024, 2048, 4096]);
    assert_eq!(block_size(1 << 32 | 512), Err(EINVAL));
}

/// loop(4): SET_STATUS changes only AUTOCLEAR and PARTSCAN among the flags.
/// A caller hands back what GET_STATUS64 gave it, so the others are ignored.
#[test]
fn k40_set_status_keeps_the_flags_it_may_not_change() {
    let before = Settings::configured(&config(|c| c.info.flags = LO_FLAGS_READ_ONLY), true).unwrap();
    let mut info = before.info(7, 0x42, 99);
    assert_eq!((info.number, info.device, info.inode, info.rdevice), (7, 0x42, 99, 0));
    assert_eq!(info.flags, LO_FLAGS_READ_ONLY);

    info.flags = LO_FLAGS_AUTOCLEAR;
    info.offset = 512;
    let after = before.changed(&info).unwrap();
    assert!(after.read_only, "SET_STATUS64 made a read-only device writable");
    assert!(after.autoclear);
    assert_eq!((after.offset, after.block_size), (512, before.block_size));

    // What a device cannot have is refused, not ignored.
    for flag in [LO_FLAGS_PARTSCAN, LO_FLAGS_DIRECT_IO] {
        info.flags = LO_FLAGS_AUTOCLEAR | flag;
        assert_eq!(before.changed(&info).unwrap_err(), EINVAL, "flag {flag}");
    }
}

/// The name a caller fills to its last byte still ends in NUL when read back.
#[test]
fn k40_the_file_name_ends_in_nul() {
    let settings = Settings::configured(&config(|c| c.info.file_name = [b'x'; 64]), true).unwrap();
    let name = settings.info(0, 0, 0).file_name;
    assert_eq!((name[62], name[63]), (b'x', 0));
}

#[test]
fn k40_size_is_the_whole_sectors_between_the_offset_and_the_limit() {
    let sectors = |offset, size_limit, block_size, file| {
        Settings { offset, size_limit, block_size, ..Settings::NEW }.sectors(file)
    };
    assert_eq!(sectors(0, 0, 512, 10 * 512), 10);
    assert_eq!(sectors(0, 0, 512, 10 * 512 + 511), 10, "a part of a sector is not addressable");
    assert_eq!(sectors(512, 0, 512, 10 * 512), 9);
    assert_eq!(sectors(512, 1024, 512, 10 * 512), 2);
    assert_eq!(sectors(512, 1 << 40, 512, 10 * 512), 9, "a limit past the file does not extend it");
    assert_eq!(sectors(0, 0, 4096, 10 * 512), 1);
    assert_eq!(sectors(4096, 0, 512, 512), 0, "an offset past the file");
}

#[test]
fn k40_requests_are_for_root_only() {
    assert_eq!(admit(0), Ok(()));
    assert_eq!(admit(1000), Err(EPERM));
}
