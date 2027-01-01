//! The block-map controls' encodings: FS_IOC_FIEMAP (ioctl_fiemap(2)),
//! FIBMAP (ioctl_list(2)) and FITRIM (fstrim(8)). The request numbers are the
//! `_IOC` encodings ioctl(2) describes; the structures are the man pages' own.
/// One run of a file's mapping (`FileSystem::map_extents`): its file
/// offset, its first byte on the filesystem's device (absent while its
/// data is not yet allocated, FIEMAP_EXTENT_DELALLOC), its length, and what
/// else `fiemap` tells of it, as FIEMAP_EXTENT_UNWRITTEN.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileExtent {
    pub logical: u64,
    pub physical: Option<u64>,
    pub length: u64,
    pub flags: u32,
}

/// FS_IOC_FIEMAP, `_IOWR('f', 11, struct fiemap)` with its 32-byte header.
pub const FS_IOC_FIEMAP: u64 = 0xC020_660B;
/// FIBMAP, `_IO(0x00, 1)`, an `int *` (ioctl_list(2)).
pub const FIBMAP: u64 = 1;
/// FITRIM, `_IOWR('X', 121, struct fstrim_range)` (fstrim(8)).
pub const FITRIM: u64 = 0xC018_5879;

/// FIEMAP_FLAG_SYNC: write the file back before mapping it.
pub const FIEMAP_FLAG_SYNC: u32 = 0x1;
/// FIEMAP_FLAG_XATTR: map the extended attributes instead, where a filesystem
/// keeps them in a place of their own (`FileSystem::maps_attributes`).
pub const FIEMAP_FLAG_XATTR: u32 = 0x2;
/// FIEMAP_FLAG_CACHE: read the map into memory. ext4 takes it, and here each map is read.
pub const FIEMAP_FLAG_CACHE: u32 = 0x4;
pub const FIEMAP_EXTENT_LAST: u32 = 0x1;
pub const FIEMAP_EXTENT_UNKNOWN: u32 = 0x2;
pub const FIEMAP_EXTENT_DELALLOC: u32 = 0x4;
pub const FIEMAP_EXTENT_NOT_ALIGNED: u32 = 0x100;
pub const FIEMAP_EXTENT_DATA_INLINE: u32 = 0x200;
pub const FIEMAP_EXTENT_UNWRITTEN: u32 = 0x800;
/// EBADR (the rust-lang libc crate's linux binding): fm_flags asked for
/// something unsupported, and fm_flags is rewritten to name it.
pub const EBADR: i32 = 53;

/// struct fiemap without its trailing array (ioctl_fiemap(2)).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct Fiemap {
    pub start: u64,
    pub length: u64,
    pub flags: u32,
    pub mapped_extents: u32,
    pub extent_count: u32,
    pub reserved: u32,
}

/// struct fiemap_extent (ioctl_fiemap(2)), 56 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FiemapExtent {
    pub logical: u64,
    pub physical: u64,
    pub length: u64,
    pub reserved64: [u64; 2],
    pub flags: u32,
    pub reserved: [u32; 3],
}

/// struct fstrim_range: start, len and minlen in bytes (fstrim(8)).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FstrimRange {
    pub start: u64,
    pub len: u64,
    pub minlen: u64,
}

/// The fm_flags bits a request asks for that the filesystem does not answer.
pub fn unsupported_flags(flags: u32, maps_attributes: bool) -> u32 {
    flags & !(FIEMAP_FLAG_SYNC | if maps_attributes { FIEMAP_FLAG_XATTR | FIEMAP_FLAG_CACHE } else { 0 })
}

/// FIEMAP's answer from the runs at or after fm_start, fewer than `limit`
/// of them when they reach the end of the file: the runs that begin before
/// `end`, at most `count` of them, or only their number when `count` is 0.
/// The extents come as an iterator, so the reply needs no allocation.
pub fn answer(
    runs: &[FileExtent], limit: usize, end: u64, count: u32,
) -> (u32, impl Iterator<Item = FiemapExtent> + '_) {
    let complete = runs.len() < limit;
    let in_range = runs.iter().take_while(|run| run.logical < end).count();
    let mapped = if count == 0 { 0 } else { in_range.min(count as usize) };
    let reported = if count == 0 { in_range.min(u32::MAX as usize) } else { mapped };
    let extents = runs[..mapped].iter().enumerate().map(move |(index, run)| {
        let mut flags = run.flags | match run.physical {
            Some(_) => 0,
            None => FIEMAP_EXTENT_DELALLOC | FIEMAP_EXTENT_UNKNOWN,
        };
        if complete && index + 1 == runs.len() {
            flags |= FIEMAP_EXTENT_LAST;
        }
        FiemapExtent { logical: run.logical, physical: run.physical.unwrap_or(0), length: run.length, flags, ..FiemapExtent::default() }
    });
    (reported as u32, extents)
}

/// FIBMAP: the device block, in units of `unit` bytes, holding file byte
/// `offset`, or 0 when no run with a device byte maps it.
pub fn device_block(runs: &[FileExtent], offset: u64, unit: u32) -> u64 {
    runs.iter()
        .find(|run| run.logical <= offset && offset - run.logical < run.length)
        .and_then(|run| run.physical.map(|physical| (physical + (offset - run.logical)) / u64::from(unit)))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec::Vec;

    fn run(logical: u64, physical: Option<u64>, length: u64) -> FileExtent {
        FileExtent { logical, physical, length, flags: 0 }
    }

    #[test]
    fn fiemap_reports_the_runs_in_range_and_marks_the_files_last() {
        assert_eq!(core::mem::size_of::<Fiemap>(), 32);
        assert_eq!(core::mem::size_of::<FiemapExtent>(), 56);
        assert_eq!(core::mem::size_of::<FstrimRange>(), 24);
        let runs = [run(0, Some(81920), 8192), run(20480, None, 4096)];
        let reply = |limit, end, count| {
            let (mapped, extents) = answer(&runs, limit, end, count);
            (mapped, extents.collect::<Vec<_>>())
        };
        // Both runs: the unallocated one DELALLOC, the file's last LAST.
        let (mapped, extents) = reply(9, u64::MAX, 8);
        assert_eq!(mapped, 2);
        assert_eq!((extents[0].logical, extents[0].physical, extents[0].length, extents[0].flags), (0, 81920, 8192, 0));
        assert_eq!(extents[1].flags, FIEMAP_EXTENT_DELALLOC | FIEMAP_EXTENT_UNKNOWN | FIEMAP_EXTENT_LAST);
        // A count of 0 asks only how many runs begin in the range.
        assert_eq!(reply(usize::MAX, u64::MAX, 0), (2, Vec::new()));
        assert_eq!(reply(usize::MAX, 20480, 0).0, 1);
        // The array's room bounds the answer; a run past it is not the last.
        let (mapped, extents) = reply(2, u64::MAX, 1);
        assert_eq!((mapped, extents.len(), extents[0].flags), (1, 1, 0));
        // A run the limit cuts off does not carry LAST.
        let (_, extents) = reply(2, u64::MAX, 8);
        assert_eq!(extents[1].flags & FIEMAP_EXTENT_LAST, 0);
        // The range's end leaves out a later run, which is then not the last reported.
        let (mapped, extents) = reply(9, 4096, 8);
        assert_eq!((mapped, extents[0].flags), (1, 0));
        assert_eq!(unsupported_flags(FIEMAP_FLAG_SYNC, false), 0);
        assert_eq!(unsupported_flags(FIEMAP_FLAG_SYNC | FIEMAP_FLAG_XATTR | 0x100, false), FIEMAP_FLAG_XATTR | 0x100);
        assert_eq!(unsupported_flags(FIEMAP_FLAG_SYNC | FIEMAP_FLAG_XATTR | 0x100, true), 0x100);
    }

    #[test]
    fn fibmap_names_the_device_block_or_zero() {
        let runs = [run(0, Some(81920), 8192), run(20480, None, 4096)];
        assert_eq!(device_block(&runs, 0, 4096), 20);
        assert_eq!(device_block(&runs, 4096, 4096), 21);
        assert_eq!(device_block(&runs, 12288, 4096), 0, "a hole");
        assert_eq!(device_block(&runs, 20480, 4096), 0, "unallocated data");
    }
}
