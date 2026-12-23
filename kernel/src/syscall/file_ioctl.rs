//! Controls answered the same way for each filesystem on an open regular
//! file or directory: inode flags (ioctl_iflags(2)), block maps
//! (ioctl_fiemap(2), and FIBMAP from ioctl_list(2)), and FITRIM (fstrim(8)). The encodings are in
//! `fs::vfs::fiemap` and `fs::attrs::inode_flags`.

use super::errno::{EAGAIN, EINVAL, EOPNOTSUPP, EPERM, ERANGE, EROFS, ENOTTY};
use super::SyscallResult;
use crate::fs::attrs::inode_flags::{self, FS_IOC32_GETFLAGS, FS_IOC32_SETFLAGS, FS_IOC_GETFLAGS, FS_IOC_SETFLAGS};
use crate::fs::vfs::fiemap::{self, Fiemap, FiemapExtent, FstrimRange, FIBMAP, FITRIM, FIEMAP_FLAG_SYNC, FS_IOC_FIEMAP};
use crate::fs::vfs::freeze::{FIFREEZE, FITHAW};
use crate::fs::vfs::VNode;

/// The control `request` on `node`, open as descriptor `fd`. A request
/// this returns no result for goes to the filesystem's own `ioctl`.
pub fn dispatch(node: &VNode, fd: i32, request: u64, arg: u64) -> Option<SyscallResult> {
    let result = match request {
        FS_IOC_GETFLAGS | FS_IOC32_GETFLAGS => get_flags(node, arg),
        FS_IOC_SETFLAGS | FS_IOC32_SETFLAGS => set_flags(node, fd, arg),
        FS_IOC_FIEMAP => map(node, arg),
        FIBMAP => fibmap(node, arg),
        FITRIM => fitrim(arg),
        FIFREEZE | FITHAW => freeze(node, request == FIFREEZE),
        _ => return None,
    };
    Some(match result {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno as u64),
    })
}

fn root() -> bool {
    matches!(super::handlers::sys_geteuid(), SyscallResult::Ok(0))
}

fn fault(error: u64) -> i32 {
    error as i32
}

fn get_flags(node: &VNode, arg: u64) -> Result<u64, i32> {
    if node.filesystem.inode_flags() == 0 {
        return Err(ENOTTY);
    }
    let flags = node.filesystem.getattr(node.ino).map_err(|e| e.0)?.flags;
    super::userptr::copy_to_user(arg as *mut u32, &flags).map_err(fault)?;
    Ok(0)
}

/// ioctl_iflags(2): the owner or root may change the flags, and only root
/// (CAP_LINUX_IMMUTABLE) the immutable and append-only ones.
fn set_flags(node: &VNode, fd: i32, arg: u64) -> Result<u64, i32> {
    let fs = &node.filesystem;
    let supported = fs.inode_flags();
    if supported == 0 {
        return Err(ENOTTY);
    }
    let new = super::userptr::copy_from_user(arg as *const u32).map_err(fault)?;
    if new & !supported != 0 {
        return Err(EOPNOTSUPP);
    }
    if super::metadata::descriptor_entry(fd).map_err(fault)?.mount_flags().read_only {
        return Err(EROFS);
    }
    let euid = crate::fs::permissions::Credentials::current(false).map_err(fault)?.euid;
    // Bound contention so the call returns to signal delivery, as chmod does.
    for _ in 0..16 {
        let attrs = fs.getattr(node.ino).map_err(|e| e.0)?;
        inode_flags::may_set(attrs.flags, euid, attrs.attrs.uid, new)?;
        match fs.set_inode_flags(node.ino, attrs.flags, new) {
            Err(error) if error.0 == EAGAIN => continue,
            result => return result.map(|()| 0).map_err(|e| e.0),
        }
    }
    Err(EAGAIN)
}

fn map(node: &VNode, arg: u64) -> Result<u64, i32> {
    let mut header: Fiemap = super::userptr::copy_from_user(arg as *const Fiemap).map_err(fault)?;
    let unsupported = fiemap::unsupported_flags(header.flags);
    if unsupported != 0 {
        header.flags = unsupported;
        super::userptr::copy_to_user(arg as *mut Fiemap, &header).map_err(fault)?;
        return Err(fiemap::EBADR);
    }
    let size = core::mem::size_of::<FiemapExtent>() as u64;
    let array = arg.checked_add(core::mem::size_of::<Fiemap>() as u64).ok_or(EINVAL)?;
    if u64::from(header.extent_count).checked_mul(size).and_then(|bytes| array.checked_add(bytes)).is_none() {
        return Err(EINVAL);
    }
    if header.flags & FIEMAP_FLAG_SYNC != 0 {
        node.filesystem.fsync(node, false).map_err(|e| e.0)?;
    }
    let limit = fiemap::run_limit(header.extent_count);
    let (_, runs) = node.filesystem.map_extents(node, header.start, limit).map_err(|e| e.0)?;
    let end = header.start.saturating_add(header.length);
    let (mapped, extents) = fiemap::answer(&runs, limit, end, header.extent_count);
    for (index, extent) in extents.enumerate() {
        let at = array + index as u64 * size;
        super::userptr::copy_to_user(at as *mut FiemapExtent, &extent).map_err(fault)?;
    }
    header.mapped_extents = mapped;
    super::userptr::copy_to_user(arg as *mut Fiemap, &header).map_err(fault)?;
    Ok(0)
}

/// FIBMAP: the device block holding file block `*arg`, in the filesystem's
/// block size, or 0 for a hole or unallocated data. Root only (CAP_SYS_RAWIO).
fn fibmap(node: &VNode, arg: u64) -> Result<u64, i32> {
    if !root() {
        return Err(EPERM);
    }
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

/// FITRIM: root only (CAP_SYS_ADMIN). No Breenix block driver sends a
/// discard yet, so after its argument checks each filesystem answers
/// EOPNOTSUPP, the answer for a device that cannot discard.
fn fitrim(arg: u64) -> Result<u64, i32> {
    if !root() {
        return Err(EPERM);
    }
    super::userptr::copy_from_user(arg as *const FstrimRange).map_err(fault)?;
    Err(EOPNOTSUPP)
}

/// FIFREEZE and FITHAW (fsfreeze(8)) on the filesystem holding `node`: root
/// only (CAP_SYS_ADMIN). The argument is unused. A filesystem that cannot
/// freeze answers EOPNOTSUPP; `fs::vfs::freeze` gives the other errors.
fn freeze(node: &VNode, freeze: bool) -> Result<u64, i32> {
    if !root() {
        return Err(EPERM);
    }
    let fs = &node.filesystem;
    let result = if freeze { fs.freeze() } else { fs.thaw() };
    result.map(|()| 0).map_err(|error| error.0)
}
