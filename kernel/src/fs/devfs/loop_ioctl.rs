//! loop(4)'s requests on `/dev/loop-control` and on an open `/dev/loop<N>`
//! (docs/devices/loop-devices.md). Each one is root's alone.

use crate::block::loop_abi::*;
use super::{disks, DeviceType};
use crate::block::{loop_file::File, loops};
use crate::process::privilege::{require, Operation};
use crate::syscall::errno::*;
use crate::syscall::{metadata, userptr};

/// A loop request takes CAP_SYS_ADMIN (capabilities(7)).
fn root() -> Result<(), u64> {
    require(Operation::Administer)
}

/// `/dev/loop-control`. Each request answers with the device's number.
pub fn control(request: u64, arg: u64) -> Result<u64, u64> {
    let answer = match request {
        LOOP_CTL_ADD | LOOP_CTL_REMOVE | LOOP_CTL_GET_FREE => {
            root()?;
            match request {
                LOOP_CTL_ADD => loops::add(arg as i64),
                LOOP_CTL_REMOVE => loops::remove(arg as i64).inspect(|_| forget(arg as u8, true)),
                _ => loops::get_free(),
            }
        }
        _ => Err(ENOTTY),
    };
    answer.map(u64::from).map_err(|errno| errno as u64)
}

/// A request on an open `/dev/loop<number>`, if it is a loop device's. `own`
/// is how many claims that open has on the device.
pub fn device(number: u8, request: u64, arg: u64, own: usize) -> Option<Result<u64, u64>> {
    if !(LOOP_SET_FD..=LOOP_CONFIGURE).contains(&request) {
        return None;
    }
    Some(root().and_then(|()| dispatch(number, request, arg, own)).map(|()| 0))
}

fn dispatch(number: u8, request: u64, arg: u64, own: usize) -> Result<(), u64> {
    let scanned = loops::scanned(number);
    change(number, request, arg, own)?;
    // LO_FLAGS_PARTSCAN: read the table of a new file, and once the flag is
    // set, or the blocks have moved. A table that cannot be read names no
    // partitions, and the file stays attached.
    if loops::scanned(number).is_some_and(|now| scanned != Some(now)) {
        if let Some(device) = loops::open(number) {
            let _ = disks::read_table_again(&device);
        }
    }
    Ok(())
}

fn change(number: u8, request: u64, arg: u64, own: usize) -> Result<(), u64> {
    let done = match request {
        LOOP_SET_FD => return attach(number, arg as i32, |writable| {
            Ok(Settings { read_only: !writable, ..Settings::NEW })
        }),
        LOOP_CONFIGURE => {
            let config: Config = userptr::copy_from_user(arg as *const Config)?;
            return attach(number, config.fd as i32, |writable| Settings::configured(&config, writable));
        }
        LOOP_CLR_FD => loops::detach(number).inspect(|()| forget(number, false)),
        LOOP_SET_STATUS64 => {
            let info: Info64 = userptr::copy_from_user(arg as *const Info64)?;
            loops::set_status(number, &info, own)
        }
        LOOP_GET_STATUS64 => {
            let info = loops::status(number).map_err(|errno| errno as u64)?;
            return userptr::copy_to_user(arg as *mut Info64, &info);
        }
        LOOP_SET_CAPACITY => loops::set_capacity(number, own),
        LOOP_SET_BLOCK_SIZE => loops::set_block_size(number, arg, own),
        // Direct I/O is off, and turning it on is a stub.
        LOOP_SET_DIRECT_IO => loops::status(number).and_then(|_| if arg == 0 { Ok(()) } else { Err(EINVAL) }),
        // LOOP_CHANGE_FD, and the status requests with the older structure.
        _ => Err(ENOTTY),
    };
    done.map_err(|errno| errno as u64)
}

/// The nodes of a loop device's partitions went, and with `whole` its own.
fn forget(number: u8, whole: bool) {
    super::changed::forget(|ino| {
        ino >> 8 == DeviceType::LoopPartition(number, 0).inode() >> 8 || whole && ino == DeviceType::Loop(number).inode()
    });
}

fn attach(number: u8, fd: i32, settings: impl FnOnce(bool) -> Result<Settings, i32>) -> Result<(), u64> {
    let entry = metadata::io_entry(fd)?;
    let writable = entry.writable();
    let attached = File::new(entry).and_then(|(mut file, id)| {
        let settings = settings(writable)?;
        // `loops::attach` decides. This keeps a request that will be refused
        // from refusing the file's other writers meanwhile.
        if loops::listing(number).is_some() {
            return Err(EBUSY);
        }
        if !settings.read_only {
            file.exclude_writers()?;
        }
        loops::attach(number, file, id, settings)
    });
    attached.map_err(|errno| errno as u64)
}

crate::syscall::plain_data::plain_data! {
    Config { fd, block_size, info, reserved }
    Info64 { device, inode, rdevice, offset, size_limit, number, encrypt_type, encrypt_key_size, flags, file_name, crypt_name, encrypt_key, init }
}
