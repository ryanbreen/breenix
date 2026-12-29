//! statx(2) basic metadata for x86-64 and AArch64. Use the default value
//! for optional fields outside STATX_BASIC_STATS.
use super::Stat;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Timestamp {
    seconds: i64,
    nanos: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(super) struct Statx {
    mask: u32,
    blksize: u32,
    attributes: u64,
    nlink: u32,
    uid: u32,
    gid: u32,
    mode: u16,
    spare: u16,
    ino: u64,
    size: u64,
    blocks: u64,
    attributes_mask: u64,
    atime: Timestamp,
    btime: Timestamp,
    ctime: Timestamp,
    mtime: Timestamp,
    rdev_major: u32,
    rdev_minor: u32,
    dev_major: u32,
    dev_minor: u32,
    extensions: [u64; 14],
}

const _: () = assert!(core::mem::size_of::<Statx>() == 256);

impl Statx {
    /// What a process in user namespace `own` reads.
    pub(super) fn to(st: &Stat, own: &crate::process::user_ns::UserNs) -> Self {
        let major = |dev: u64| ((dev >> 8) & 0xfff | (dev >> 32) & 0xfffff000) as u32;
        let minor = |dev: u64| (dev & 0xff | (dev >> 12) & 0xffffff00) as u32;
        let time = |seconds, ns: i64| Timestamp { seconds, nanos: ns as u32, reserved: 0 };
        Self {
            mask: 0x7ff, // STATX_BASIC_STATS
            blksize: st.st_blksize as u32,
            nlink: st.st_nlink as u32,
            uid: own.uid(st.st_uid),
            gid: own.gid(st.st_gid),
            mode: st.st_mode as u16,
            ino: st.st_ino,
            size: st.st_size as u64,
            blocks: st.st_blocks as u64,
            atime: time(st.st_atime, st.st_atime_nsec),
            ctime: time(st.st_ctime, st.st_ctime_nsec),
            mtime: time(st.st_mtime, st.st_mtime_nsec),
            rdev_major: major(st.st_rdev),
            rdev_minor: minor(st.st_rdev),
            dev_major: major(st.st_dev),
            dev_minor: minor(st.st_dev),
            ..Self::default()
        }
    }
}
