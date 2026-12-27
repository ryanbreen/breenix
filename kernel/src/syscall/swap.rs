//! swapon(2) and swapoff(2) (docs/devices/swap.md).

use super::errno::{EBUSY, EINVAL, EIO, ENOENT, ENOMEM, EROFS};
use super::userptr::copy_path_bytes_from_user;
use super::SyscallResult;
use crate::block::claims::{Claim, Extent};
use crate::block::{loops, BlockDevice, BlockError};
use crate::fs::devfs::{self, disks};
use crate::fs::namei::{self, Target};
use crate::memory::swap::header::{self, PAGE};
use crate::memory::swap::slots::Slots;
use crate::memory::swap as areas;
use crate::process::privilege::{require, Operation};
use alloc::boxed::Box;

fn result(value: Result<(), u64>) -> SyscallResult {
    match value {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// The disk or partition a path names. swapon(2) and swapoff(2) give EINVAL
/// for a path that is no block device. Files are not used for swap here, on
/// any filesystem.
fn node(path: u64) -> Result<disks::Node, u64> {
    let path = copy_path_bytes_from_user(path)?;
    let found = namei::resolve_bytes(&path, true)?;
    match found.target {
        Target::Absent { .. } => Err(ENOENT as u64),
        Target::Virtual => {
            let name = found.path.strip_prefix(b"/dev/").ok_or(EINVAL as u64)?;
            let device = core::str::from_utf8(name).ok().and_then(devfs::lookup).ok_or(ENOENT as u64)?;
            disks::Node::of(device.device_type).ok_or(EINVAL as u64)
        }
        _ => Err(EINVAL as u64),
    }
}

pub fn sys_swapon(path: u64, flags: u32) -> SyscallResult {
    result((|| {
        require(Operation::Swap)?;
        let request = header::request(flags).ok_or(EINVAL as u64)?;
        let node = node(path)?;
        let (device, claim) = disks::claimed(node, Claim::swap)?;
        // An area has no place anywhere on the installed system's disk.
        let disk = Extent { first: 0, sectors: u64::MAX, ..device.extent() };
        if disks::holds_install(disk).map_err(disks::table_errno)? {
            return Err(EBUSY as u64);
        }
        if device.is_read_only() {
            return Err(EROFS as u64);
        }
        if let disks::Node::Loop(number) = node {
            loops::sole_swap(number).map_err(|errno| errno as u64)?;
        }
        let slots = Slots::new(last_page(device.as_ref())?).ok_or(ENOMEM as u64)?;
        if request.discard {
            // swapon(2): the area is discarded if the device can do that.
            let block = PAGE as u64 / device.block_size() as u64;
            let _unsupported = device.discard(block, u64::from(slots.total()) * block);
        }
        areas::turn_on(node.name(), device, claim, slots, request.priority)
    })())
}

/// The last page the device's header gives the area.
fn last_page(device: &dyn BlockDevice) -> Result<u32, u64> {
    let size = device.block_size();
    if size == 0 || PAGE % size != 0 {
        return Err(EINVAL as u64);
    }
    let bytes = device.num_blocks().saturating_mul(size as u64);
    if bytes < PAGE as u64 {
        return Err(EINVAL as u64);
    }
    let mut page = Box::<[u8; PAGE]>::try_new_zeroed().map_err(|_| ENOMEM as u64)?;
    // SAFETY: zeros are a valid array of bytes, and the box is this call's.
    let page = unsafe { page.assume_init_mut() };
    areas::read_page(device, 0, page).map_err(|error| match error {
        BlockError::OutOfMemory => ENOMEM as u64,
        _ => EIO as u64,
    })?;
    header::last_page(page, bytes).ok_or(EINVAL as u64)
}

pub fn sys_swapoff(path: u64) -> SyscallResult {
    result((|| {
        require(Operation::Swap)?;
        areas::turn_off(node(path)?.name())
    })())
}
