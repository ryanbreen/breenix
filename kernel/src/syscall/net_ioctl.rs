//! Socket ioctls: netdevice(7), route(8), arp(7), and Breenix's two DHCP
//! requests. The structures are copied here; `net::control` does the work with
//! no user memory in reach of its locks.

use super::errno::{EFAULT, EINVAL, ENOTTY, EOPNOTSUPP};
use super::userptr::{copy_from_user, copy_to_user};
use super::SyscallResult;
use crate::net::interface::{Name, IFNAMSIZ};
use crate::net::{control, netdevice};
use crate::process::privilege::{allowed, require, Operation};

/// `struct ifconf`: a buffer length, and the buffer's address.
#[repr(C)]
#[derive(Clone, Copy)]
struct IfConf {
    len: i32,
    buffer: u64,
}

/// Carry out `request` on a socket; `inet` is false for a Unix socket.
pub fn dispatch(inet: bool, request: u64, arg: u64) -> SyscallResult {
    match handle(inet, request, arg) {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn handle(inet: bool, request: u64, arg: u64) -> Result<(), u64> {
    let errno = |errno: i32| errno as u64;
    // Requests outside the sockets' range belong to some other device.
    if request & !0xff != 0x8900 || (!inet && netdevice::inet_only(request)) {
        return Err(ENOTTY as u64);
    }
    if netdevice::privileged(request) {
        require(Operation::NetAdmin)?;
    }
    match request {
        netdevice::SIOCGIFCONF => interface_list(arg),
        netdevice::SIOCADDRT | netdevice::SIOCDELRT => {
            let entry: [u8; netdevice::RTENTRY_SIZE] = copy_from_user(arg as *const _)?;
            let mut device = [0; 8];
            device.copy_from_slice(&entry[netdevice::RT_DEV..netdevice::RT_DEV + 8]);
            let name = match u64::from_ne_bytes(device) {
                0 => None,
                name => Some(device_name(name)?),
            };
            control::route(request == netdevice::SIOCADDRT, &entry, name.as_ref()).map_err(errno)
        }
        netdevice::SIOCGARP | netdevice::SIOCSARP | netdevice::SIOCDARP => {
            let mut arpreq: [u8; netdevice::ARPREQ_SIZE] = copy_from_user(arg as *const _)?;
            control::neighbor(request, &mut arpreq).map_err(errno)?;
            if request == netdevice::SIOCGARP {
                copy_to_user(arg as *mut _, &arpreq)?;
            }
            Ok(())
        }
        // DHCP on an interface's name; a tunnel request on any other.
        netdevice::SIOCDEVPRIVATE..=netdevice::SIOCCHGTUNNEL => {
            let name: Name = copy_from_user(arg as *const _)?;
            let root = crate::fs::permissions::Credentials::current(false)
                .is_ok_and(|cred| allowed(&cred, Operation::NetAdmin));
            let privileged = || require(Operation::NetAdmin).map_err(|errno| errno as i32);
            control::private_request(request, &name, root, privileged).map_err(errno)
        }
        _ if netdevice::known_interface_request(request) => {
            let mut ifreq: [u8; netdevice::IFREQ_SIZE] = copy_from_user(arg as *const _)?;
            control::interface(request, &mut ifreq).map_err(errno)?;
            if !netdevice::privileged(request) {
                copy_to_user(arg as *mut _, &ifreq)?;
            }
            Ok(())
        }
        _ => Err(EOPNOTSUPP as u64),
    }
}

/// Copy the NUL-terminated device name at `address`, a byte at a time so that
/// a short name at the end of a mapping is read in full.
fn device_name(address: u64) -> Result<Name, u64> {
    let mut name = [0; IFNAMSIZ];
    for at in 0..IFNAMSIZ - 1 {
        let from = address.checked_add(at as u64).ok_or(EFAULT as u64)?;
        name[at] = copy_from_user(from as *const u8)?;
        if name[at] == 0 {
            break;
        }
    }
    Ok(name)
}

/// SIOCGIFCONF: whole `ifreq` entries while they fit. Without a buffer, only
/// the length they need.
fn interface_list(arg: u64) -> Result<(), u64> {
    let mut conf: IfConf = copy_from_user(arg as *const _)?;
    let (rows, count) = control::configured();
    let mut copied = count;
    if conf.buffer != 0 {
        let room = usize::try_from(conf.len).map_err(|_| EINVAL as u64)?;
        copied = count.min(room / netdevice::IFREQ_SIZE);
        for (at, row) in rows[..copied].iter().enumerate() {
            let to = conf.buffer.checked_add((at * netdevice::IFREQ_SIZE) as u64);
            copy_to_user(to.ok_or(EFAULT as u64)? as *mut _, row)?;
        }
    }
    conf.len = (copied * netdevice::IFREQ_SIZE) as i32;
    copy_to_user(arg as *mut i32, &conf.len)
}
