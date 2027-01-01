//! What chmod(2), chown(2), and utimensat(2) have made of the nodes of /dev. It lasts until the node goes or the system
//! starts anew, as with a file system in memory. Virtual terminals and the seat keep their own owners, and terminals
//! keep their own times, which reads and writes move, in whole seconds.
use super::{DeviceType, seat};
use crate::fs::{
    attrs::InodeAttrs,
    permissions::Credentials,
    vfs::{attributes::{change_metadata, timestamp_change, AttributeChange, Metadata, TimesAccess}, Timestamp},
};
use crate::sync::SpinLock;
use crate::syscall::errno::ENOMEM;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

/// Access, modification, and status change, as far as they are set.
type Times = [Option<Timestamp>; 3];

#[derive(Clone, Copy)]
struct Changed {
    ino: u64,
    owner: Option<Metadata>,
    times: Times,
}

/// By inode number. There is one at most for each node that there is.
static CHANGED: SpinLock<Vec<Changed>> = SpinLock::new(Vec::new());
/// Without any, an open of a device takes no lock for this.
static ANY: AtomicBool = AtomicBool::new(false);

fn find(ino: u64) -> Option<Changed> {
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    let all = CHANGED.lock();
    all.binary_search_by_key(&ino, |node| node.ino).ok().map(|at| all[at])
}

/// The owner, group, and mode that a node was given.
pub fn owner(device: DeviceType) -> Option<Metadata> {
    find(device.inode())?.owner
}

pub fn times(device: DeviceType) -> Option<Times> {
    find(device.inode()).map(|node| node.times)
}

/// Change what is kept of a node, unless `change` refuses.
fn update(ino: u64, change: impl FnOnce(&mut Changed) -> Result<(), u64>) -> Result<(), u64> {
    let mut all = CHANGED.lock();
    let at = all.binary_search_by_key(&ino, |node| node.ino);
    let mut node = at.map_or(Changed { ino, owner: None, times: [None; 3] }, |at| all[at]);
    change(&mut node)?;
    let (sec, nsec) = crate::time::get_real_time_ns();
    node.times[2] = Some(Timestamp { sec, nsec: nsec as u32 });
    match at {
        Ok(at) => all[at] = node,
        Err(at) => {
            all.try_reserve(1).map_err(|_| ENOMEM as u64)?;
            all.insert(at, node);
        }
    }
    ANY.store(true, Ordering::Release);
    Ok(())
}

/// chmod(2) or chown(2) on a node.
pub fn change(device: DeviceType, change: AttributeChange, cred: &Credentials) -> Result<(), u64> {
    match device {
        DeviceType::Vt(number) => super::change_vt_metadata(number, change, cred),
        DeviceType::Seat => seat::change_metadata(change, cred),
        _ => update(device.inode(), |node| {
            let first = device.first_attrs();
            let mut owner = node.owner.unwrap_or((first.uid, first.gid, first.permissions()));
            change_metadata(&mut owner, first.mode & 0o170000, change, cred)?;
            node.owner = Some(owner);
            Ok(())
        }),
    }
}

/// utimensat(2) on a node.
pub fn set_times(
    device: DeviceType, atime: Option<Timestamp>, mtime: Option<Timestamp>, cred: &Credentials, access: TimesAccess,
) -> Result<(), u64> {
    let kept = match device {
        DeviceType::Vt(number) => crate::tty::times::vt(usize::from(number)),
        DeviceType::Seat => Some(&crate::tty::times::SEAT),
        _ => None,
    };
    if let Some(kept) = kept {
        timestamp_change(device.attrs(), atime, mtime, cred, access)?;
        kept.set(atime.map(|time| time.sec), mtime.map(|time| time.sec));
        return Ok(());
    }
    update(device.inode(), |node| {
        let attrs = with_owner(device.first_attrs(), node.owner);
        timestamp_change(attrs, atime, mtime, cred, access)?;
        node.times = [atime.or(node.times[0]), mtime.or(node.times[1]), None];
        Ok(())
    })
}

pub(super) fn with_owner(first: InodeAttrs, owner: Option<Metadata>) -> InodeAttrs {
    owner.map_or(first, |(uid, gid, mode)| InodeAttrs::of(first.mode & 0o170000 | mode, uid, gid))
}

/// These nodes went away. One that comes again under the same number is a new one.
pub fn forget(gone: impl Fn(u64) -> bool) {
    if ANY.load(Ordering::Acquire) {
        CHANGED.lock().retain(|node| !gone(node.ino));
    }
}
