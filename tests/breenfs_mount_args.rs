//! Pure mount validation, independent of devices, namespaces and user pointers.
#[path = "../kernel/src/syscall/errno.rs"]
pub mod errno;
pub mod syscall {
    pub use crate::errno;
}
#[path = "../kernel/src/fs/breenfs/mount_args.rs"]
mod mount_args;
use mount_args::Source;

#[test]
fn disk_mount_arguments_and_magic() {
    use errno::{EINVAL, EPERM};
    let cases: &[(u32, u64, &[u8], Result<Source, u64>)] = &[
        (0, 1, b"/dev/disk0", Ok(Source::Disk(0, 0))),
        (0, 1, b"/dev/disk9", Ok(Source::Disk(9, 0))),
        (0, 1, b"/dev/disk10", Ok(Source::Disk(10, 0))),
        (0, 1, b"/dev/disk255", Ok(Source::Disk(255, 0))),
        (1000, 1, b"/dev/disk0", Err(EPERM as u64)),
        (1000, 0, b"", Err(EPERM as u64)),
        (0, 0, b"/dev/disk0", Ok(Source::Disk(0, 0))),
        (0, 0, b"/dev/disk255", Ok(Source::Disk(255, 0))),
        (1000, 0, b"/dev/disk0", Err(EPERM as u64)),
        (0, 2, b"/dev/disk0", Ok(Source::Disk(0, 0))),
        (0, 0xf, b"/dev/disk0", Ok(Source::Disk(0, 0))),
        (0, 0x10, b"/dev/disk0", Err(EINVAL as u64)),
        (0, 1 << 63, b"/dev/disk0", Err(EINVAL as u64)),
        (0, 1 | (1 << 63), b"/dev/disk0", Err(EINVAL as u64)),
        (0, 1, b"", Err(EINVAL as u64)),
        (0, 1, b"disk0", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk00", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk01", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk+1", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk-1", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk256", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk99999999999999999999", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk1/", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk1\0", Err(EINVAL as u64)),
        (0, 1, b"/dev/null", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk0p1", Ok(Source::Disk(0, 1))),
        (0, 0, b"/dev/disk12p255", Ok(Source::Disk(12, 255))),
        (1000, 0, b"/dev/disk0p1", Err(EPERM as u64)),
        (0, 1, b"/dev/disk0p", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk0p0", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk0p01", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk0p256", Err(EINVAL as u64)),
        (0, 1, b"/dev/disk0p1p1", Err(EINVAL as u64)),
        (0, 1, b"/dev/diskp1", Err(EINVAL as u64)),
        (0, 0, b"/dev/loop0", Ok(Source::Loop(0))),
        (0, 1, b"/dev/loop255", Ok(Source::Loop(255))),
        (1000, 0, b"/dev/loop0", Err(EPERM as u64)),
        (0, 0, b"/dev/loop", Err(EINVAL as u64)),
        (0, 0, b"/dev/loop01", Err(EINVAL as u64)),
        (0, 0, b"/dev/loop256", Err(EINVAL as u64)),
        (0, 0, b"/dev/loop0p1", Ok(Source::LoopPart(0, 1))),
        (0, 0, b"/dev/loop0p0", Err(EINVAL as u64)),
        (0, 0, b"/dev/loop0p01", Err(EINVAL as u64)),
        (0, 0, b"/dev/loop-control", Err(EINVAL as u64)),
    ];
    for &(euid, flags, source, expected) in cases {
        assert_eq!(
            mount_args::parse(euid == 0, flags, source),
            expected,
            "euid={euid} flags={flags:#x} source={source:?}"
        );
    }
    for bit in 4..64 {
        assert_eq!(
            mount_args::parse(true, 1 | (1 << bit), b"/dev/disk0"),
            Err(EINVAL as u64)
        );
    }
    for (bytes, expected) in [
        (&b"BREENFSS"[..], true),
        (&b"BREENFSSrest"[..], true),
        (&b"BREENFSN"[..], false),
        (&b"BREENFS"[..], false),
        (&b""[..], false),
        (&[0; 8][..], false),
    ] {
        assert_eq!(mount_args::has_magic(bytes), expected, "{bytes:?}");
    }
}
