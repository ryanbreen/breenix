//! Controls answered the same way for each filesystem on an open regular
//! file or directory: inode flags and versions (ioctl_iflags(2)), block maps
//! (ioctl_fiemap(2), and FIBMAP from ioctl_list(2)), and FITRIM (fstrim(8)). The encodings are in
//! `fs::vfs::fiemap` and `fs::attrs::inode_flags`.

use super::errno::{EAGAIN, EFBIG, EINVAL, EOPNOTSUPP, EPERM, ERANGE, EROFS, ENOTTY};
use super::SyscallResult;
use crate::fs::attrs::inode_flags::{
    self, FS_IOC32_GETFLAGS, FS_IOC32_GETVERSION, FS_IOC32_SETFLAGS, FS_IOC32_SETVERSION, FS_IOC_FSGETXATTR, FS_IOC_FSSETXATTR,
    FS_IOC_GETFLAGS, FS_IOC_GETVERSION, FS_IOC_SETFLAGS, FS_IOC_SETVERSION,
};
use crate::fs::vfs::fiemap::{self, Fiemap, FiemapExtent, FstrimRange, FIBMAP, FITRIM, FIEMAP_FLAG_SYNC, FIEMAP_FLAG_XATTR, FS_IOC_FIEMAP};
use crate::fs::vfs::VNode;
use crate::process::privilege::{require, Operation};

/// The control `request` on `node`, open as descriptor `fd`. A request
/// this returns no result for goes to the filesystem's own `ioctl`.
pub fn dispatch(node: &VNode, fd: i32, request: u64, arg: u64) -> Option<SyscallResult> {
    let result = match request {
        FS_IOC_GETFLAGS | FS_IOC32_GETFLAGS => get_flags(node, arg),
        FS_IOC_SETFLAGS | FS_IOC32_SETFLAGS => set_flags(node, fd, arg),
        FS_IOC_FSGETXATTR => get_extended(node, arg),
        FS_IOC_FSSETXATTR => set_extended(node, fd, arg),
        FS_IOC_GETVERSION | FS_IOC32_GETVERSION => get_version(node, arg),
        FS_IOC_SETVERSION | FS_IOC32_SETVERSION => set_version(node),
        FS_IOC_FIEMAP => map(node, arg),
        FIBMAP => fibmap(node, arg),
        FITRIM => fitrim(arg),
        _ => return None,
    };
    Some(answer(result))
}

fn answer(result: Result<u64, i32>) -> SyscallResult {
    match result {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

fn fault(error: u64) -> i32 {
    error as i32
}

fn flags_of(node: &VNode) -> Result<u32, i32> {
    if node.filesystem.inode_flags() == 0 {
        return Err(ENOTTY);
    }
    Ok(node.filesystem.getattr(node.ino).map_err(|e| e.0)?.flags)
}

fn get_flags(node: &VNode, arg: u64) -> Result<u64, i32> {
    super::userptr::copy_to_user(arg as *mut u32, &flags_of(node)?).map_err(fault)?;
    Ok(0)
}

fn get_extended(node: &VNode, arg: u64) -> Result<u64, i32> {
    super::userptr::copy_to_user(arg as *mut [u32; 7], &inode_flags::extended(flags_of(node)?)).map_err(fault)?;
    Ok(0)
}

fn get_version(node: &VNode, arg: u64) -> Result<u64, i32> {
    let version = node.filesystem.version(node).map_err(|e| e.0)?;
    super::userptr::copy_to_user(arg as *mut u32, &version).map_err(fault)?;
    Ok(0)
}

/// FS_IOC_SETVERSION. A file keeps the number that it was made with, since the checksums of its
/// blocks and its open descriptions go by it: as on ext4 with checksums, this is no request.
fn set_version(node: &VNode) -> Result<u64, i32> {
    let attrs = node.filesystem.getattr(node.ino).map_err(|e| e.0)?;
    let cred = crate::fs::permissions::Credentials::current(false).map_err(fault)?;
    Err(if cred.owns(attrs.attrs) { ENOTTY } else { EPERM })
}

fn set_flags(node: &VNode, fd: i32, arg: u64) -> Result<u64, i32> {
    let supported = node.filesystem.inode_flags();
    if supported == 0 {
        return Err(ENOTTY);
    }
    let new = super::userptr::copy_from_user(arg as *const u32).map_err(fault)?;
    if new & !supported != 0 {
        return Err(EOPNOTSUPP);
    }
    change_flags(node, fd, |_| Ok(new))
}

fn set_extended(node: &VNode, fd: i32, arg: u64) -> Result<u64, i32> {
    if node.filesystem.inode_flags() == 0 {
        return Err(ENOTTY);
    }
    let asked = super::userptr::copy_from_user(arg as *const [u32; 7]).map_err(fault)?;
    change_flags(node, fd, |flags| inode_flags::from_extended(flags, asked))
}

/// ioctl_iflags(2): the owner or CAP_FOWNER may change the flags, and only
/// CAP_LINUX_IMMUTABLE the immutable and append-only ones. `new` gets those of now.
fn change_flags(node: &VNode, fd: i32, new: impl Fn(u32) -> Result<u32, i32>) -> Result<u64, i32> {
    let fs = &node.filesystem;
    if super::metadata::descriptor_entry(fd).map_err(fault)?.mount_flags().read_only {
        return Err(EROFS);
    }
    let cred = crate::fs::permissions::Credentials::current(false).map_err(fault)?;
    // Bound contention so the call returns to signal delivery, as chmod does.
    for _ in 0..16 {
        let attrs = fs.getattr(node.ino).map_err(|e| e.0)?;
        let new = new(attrs.flags)?;
        let fixes = cred.has(crate::process::capability::LINUX_IMMUTABLE, crate::process::user_ns::Over::First);
        inode_flags::may_set(attrs.flags, new, attrs.kind == crate::fs::vfs::NodeKind::Directory, cred.owns(attrs.attrs), fixes)?;
        match fs.set_inode_flags(node.ino, attrs.flags, new) {
            Err(error) if error.0 == EAGAIN => continue,
            result => return result.map(|()| 0).map_err(|e| e.0),
        }
    }
    Err(EAGAIN)
}

/// FS_IOC_FIEMAP. The runs come in batches, so a file with very many takes no more memory.
fn map(node: &VNode, arg: u64) -> Result<u64, i32> {
    const BATCH: usize = 1024;
    let mut header: Fiemap = super::userptr::copy_from_user(arg as *const Fiemap).map_err(fault)?;
    let fs = &node.filesystem;
    let unsupported = fiemap::unsupported_flags(header.flags, fs.maps_attributes());
    if unsupported != 0 {
        header.flags = unsupported;
        super::userptr::copy_to_user(arg as *mut Fiemap, &header).map_err(fault)?;
        return Err(fiemap::EBADR);
    }
    let size = core::mem::size_of::<FiemapExtent>() as u64;
    let array = arg.checked_add(core::mem::size_of::<Fiemap>() as u64).ok_or(EINVAL)?;
    if header.length == 0
        || u64::from(header.extent_count).checked_mul(size).and_then(|bytes| array.checked_add(bytes)).is_none() {
        return Err(EINVAL);
    }
    if header.start > fs.max_file_size().map_err(|e| e.0)? {
        return Err(EFBIG);
    }
    if header.flags & FIEMAP_FLAG_SYNC != 0 {
        fs.fsync(node, false).map_err(|e| e.0)?;
    }
    let end = header.start.saturating_add(header.length);
    let count = header.extent_count as usize;
    let (mut at, mut mapped) = (header.start, 0);
    loop {
        // One run more than the array takes shows whether the last one ends the file.
        let room = if count == 0 { BATCH } else { (count - mapped).min(BATCH) };
        let limit = room + 1;
        let runs = if header.flags & FIEMAP_FLAG_XATTR != 0 {
            fs.attribute_extent(node).map_err(|e| e.0)?.into_iter().filter(|run| run.logical + run.length > at).collect()
        } else {
            fs.map_extents(node, at, limit).map_err(|e| e.0)?.1
        };
        let (found, extents) = fiemap::answer(&runs, limit, end, if count == 0 { 0 } else { room as u32 });
        for (index, extent) in extents.enumerate() {
            let at = array + (mapped + index) as u64 * size;
            super::userptr::copy_to_user(at as *mut FiemapExtent, &extent).map_err(fault)?;
        }
        let found = found as usize;
        mapped += found;
        let more = if count == 0 { found == limit } else { found == room && mapped < count };
        let Some(last) = found.checked_sub(1).and_then(|last| runs.get(last)).filter(|_| more) else { break };
        at = last.logical.saturating_add(last.length);
    }
    header.flags &= FIEMAP_FLAG_SYNC;
    header.mapped_extents = mapped.min(u32::MAX as usize) as u32;
    super::userptr::copy_to_user(arg as *mut Fiemap, &header).map_err(fault)?;
    Ok(0)
}

/// FIBMAP: the device block holding file block `*arg`, in the filesystem's
/// block size, or 0 for a hole or unallocated data, for CAP_SYS_RAWIO only.
fn fibmap(node: &VNode, arg: u64) -> Result<u64, i32> {
    require(Operation::BlockMap).map_err(fault)?;
    let block = super::userptr::copy_from_user(arg as *const i32).map_err(fault)?;
    let block = u64::try_from(block).map_err(|_| EINVAL)?;
    // A limit of 0 asks only for the block size.
    let (unit, _) = node.filesystem.map_extents(node, 0, 0).map_err(|e| e.0)?;
    let offset = block.checked_mul(u64::from(unit)).ok_or(EINVAL)?;
    let (_, runs) = node.filesystem.map_extents(node, offset, 1).map_err(|e| e.0)?;
    let device = i32::try_from(fiemap::device_block(&runs, offset, unit)).map_err(|_| ERANGE)?;
    super::userptr::copy_to_user(arg as *mut i32, &device).map_err(fault)?;
    Ok(0)
}

/// FITRIM, for CAP_SYS_ADMIN only. No Breenix block driver sends a
/// discard yet, so after its argument checks each filesystem answers
/// EOPNOTSUPP, the answer for a device that cannot discard.
fn fitrim(arg: u64) -> Result<u64, i32> {
    require(Operation::Administer).map_err(fault)?;
    super::userptr::copy_from_user(arg as *const FstrimRange).map_err(fault)?;
    Err(EOPNOTSUPP)
}

/// FIFREEZE and FITHAW (fsfreeze(8)) on the filesystem that holds the open file
/// `fd`, for CAP_SYS_ADMIN only. A filesystem that cannot freeze answers
/// EOPNOTSUPP; `fs::vfs::freeze` gives the other errors. A socket, a pipe, /proc,
/// and /dev cannot either, and are never frozen.
pub fn freeze(fd: i32, freeze: bool) -> SyscallResult {
    if let Err(errno) = require(Operation::Administer) {
        return SyscallResult::Err(errno);
    }
    let fs = match super::metadata::io_entry(fd) {
        Ok(entry) => super::fs::held_filesystem(&entry).map(|(_, fs)| fs),
        Err(errno) => return SyscallResult::Err(errno),
    };
    answer(match (fs, freeze) {
        (Some(fs), true) => fs.freeze().map(|()| 0).map_err(|error| error.0),
        (Some(fs), false) => fs.thaw().map(|()| 0).map_err(|error| error.0),
        (None, true) => Err(EOPNOTSUPP),
        (None, false) => Err(EINVAL),
    })
}

crate::syscall::plain_data::plain_data! {
    Fiemap { start, length, flags, mapped_extents, extent_count, reserved }
    FstrimRange { start, len, minlen }
}
