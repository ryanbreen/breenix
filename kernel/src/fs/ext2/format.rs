//! Ext2's boot format registration; device selection belongs to VFS.
use crate::{
    block::BlockDevice,
    fs::{
        errno::Errno,
        vfs::{BootMount, FileSystem, Format},
    },
};
use alloc::{boxed::Box, sync::Arc, vec::Vec};

pub const FORMAT: Format = Format {
    #[cfg(feature = "fs_fault_inject")]
    fault_mount: super::fault::mount,
    kind: "ext2",
    probe,
    uuid,
    mount,
    #[cfg(not(test))]
    mount_disk: Some(super::mount_volume),
};

/// The first half of the superblock, 1024 bytes into the device whatever its
/// blocks are, or `None` where the device ends before.
fn superblock(device: &dyn BlockDevice) -> Result<Option<[u8; 512]>, Errno> {
    let block = device.block_size();
    if block == 0 || device.num_blocks().saturating_mul(block as u64) < 1536 {
        return Ok(None);
    }
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(block).map_err(|_| Errno(crate::syscall::errno::ENOMEM))?;
    bytes.resize(block, 0);
    device.read_block((1024 / block) as u64, &mut bytes).map_err(|_| Errno(crate::syscall::errno::EIO))?;
    Ok(bytes.get(1024 % block..).and_then(|rest| rest.first_chunk()).copied())
}

fn probe(device: &dyn BlockDevice) -> Result<bool, Errno> {
    Ok(superblock(device)?.is_some_and(|sector| u16::from_le_bytes([sector[56], sector[57]]) == 0xef53))
}

fn uuid(device: &dyn BlockDevice) -> Result<[u8; 16], Errno> {
    let sector = superblock(device)?.ok_or(Errno(crate::syscall::errno::EIO))?;
    Ok(sector[104..120].try_into().unwrap())
}

fn mount(
    device: Box<dyn BlockDevice>,
    target: BootMount<'_>,
) -> Result<Arc<dyn FileSystem>, Errno> {
    match target {
        BootMount::Root => crate::fs::ext2::mount_root_device(device),
        BootMount::Home => crate::fs::ext2::mount_home_device(device),
        #[cfg(not(test))]
        BootMount::Explicit(point) => return super::mount_explicit_device(device, point),
        #[cfg(test)]
        BootMount::Explicit(_) => crate::fs::ext2::mount_root_device(device),
    }
    .map_err(crate::fs::ext2::errno::errno)
}
