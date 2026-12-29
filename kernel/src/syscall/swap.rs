//! swapon(2) and swapoff(2) (docs/devices/swap.md).

use super::errno::{EBUSY, EINVAL, EIO, ENOMEM, EROFS};
use super::userptr::copy_path_bytes_from_user;
use super::SyscallResult;
use crate::block::claims::{Claim, Extent};
use crate::block::{loop_abi::Settings, loop_file::File, loops, BlockDevice, BlockError};
use crate::fs::devfs::disks;
use crate::ipc::fd::{FdKind, FileDescriptor, RegularFile};
use crate::memory::swap::header::{self, PAGE};
use crate::memory::swap::slots::Slots;
use crate::memory::swap::{self as areas, Place};
use crate::process::privilege::{require, Operation};
use alloc::boxed::Box;

fn result(value: Result<(), u64>) -> SyscallResult {
    match value {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

/// A swap area by its path: a disk or partition, or a regular file. swapon(2)
/// and swapoff(2) give EINVAL for anything else.
enum Named {
    Node(disks::Node),
    File(FileDescriptor),
}

fn named(path: u64) -> Result<Named, u64> {
    let path = copy_path_bytes_from_user(path)?;
    Ok(match disks::at_path(&path)? {
        Some(node) => Named::Node(node),
        None => Named::File(super::fs::open_regular(&path)?),
    })
}

fn regular(entry: &FileDescriptor) -> Result<&RegularFile, u64> {
    match &entry.kind {
        FdKind::RegularFile(file) => Ok(file),
        _ => Err(EINVAL as u64),
    }
}

fn place(file: &RegularFile) -> Place {
    Place::File { mount: file.open.node.mount, inode: file.open.node.ino, name: file.name.clone() }
}

/// Another program can take the device that was free.
const TRIES: u32 = 16;

/// A loop device for the swap file `entry`, which it gives back with its last
/// user, and the area's place. EINVAL for a file with holes, as writing a page
/// to one could find its filesystem full, and for one that is on no disk.
fn on_a_loop(entry: FileDescriptor) -> Result<(u8, Place), u64> {
    let place = {
        let file = regular(&entry)?;
        let attrs = file.open.fs.getattr(file.open.node.ino)?;
        if attrs.blocks.saturating_mul(512) < attrs.size || file.open.fs.disk().is_none() {
            return Err(EINVAL as u64);
        }
        place(file)
    };
    let mut settings = Settings { autoclear: true, ..Settings::NEW };
    if let Place::File { name: Some(name), .. } = &place {
        // struct loop_info64 has the first bytes of the name, and a NUL.
        let last = settings.name.len() - 1;
        for (to, from) in settings.name[..last].iter_mut().zip(name.text()?) {
            *to = from;
        }
    }
    let errno = |errno: i32| errno as u64;
    let mut tries = 0;
    loop {
        let number = loops::get_free().map_err(errno)?;
        let (mut file, id) = File::new(entry.try_snapshot().map_err(errno)?).map_err(errno)?;
        file.exclude_writers().map_err(errno)?;
        match loops::attach(number, file, id, settings) {
            Ok(()) => return Ok((number, place)),
            Err(EBUSY) if tries < TRIES => tries += 1,
            Err(error) => return Err(errno(error)),
        }
    }
}

pub fn sys_swapon(path: u64, flags: u32) -> SyscallResult {
    result((|| {
        require(Operation::Swap)?;
        let request = header::request(flags).ok_or(EINVAL as u64)?;
        let (node, place) = match named(path)? {
            Named::Node(node) => (node, Place::Device(node.name())),
            Named::File(entry) => {
                let (number, place) = on_a_loop(entry)?;
                (disks::Node::Loop(number), place)
            }
        };
        // Until the claim has the device, this is its user, and the last one
        // takes a swap file off it.
        let _user = node.loop_device().and_then(loops::open);
        let (device, claim) = disks::claimed(node, Claim::swap)?;
        // An area has no place anywhere on the installed system's disk.
        let disk = Extent { first: 0, sectors: u64::MAX, ..device.extent() };
        if disks::holds_install(disk).map_err(disks::table_errno)? {
            return Err(EBUSY as u64);
        }
        if device.is_read_only() {
            return Err(EROFS as u64);
        }
        if let Some(number) = node.loop_device() {
            loops::sole_swap(number).map_err(|errno| errno as u64)?;
        }
        let slots = Slots::new(last_page(device.as_ref())?).ok_or(ENOMEM as u64)?;
        if request.discard {
            // swapon(2): the area is discarded if the device can do that.
            let block = PAGE as u64 / device.block_size() as u64;
            let _unsupported = device.discard(block, u64::from(slots.total()) * block);
        }
        areas::turn_on(place, device, claim, slots, request.priority)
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
        // The file is not open while the area gives it back.
        let place = match named(path)? {
            Named::Node(node) => Place::Device(node.name()),
            Named::File(entry) => place(regular(&entry)?),
        };
        areas::turn_off(&place)
    })())
}
