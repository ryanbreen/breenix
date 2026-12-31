//! Socket ioctls: the urgent mark and the socket's owner (socket(7)),
//! netdevice(7), route(8), arp(7), and Breenix's two DHCP requests. The
//! structures are copied here; `net::control` does the work with no user memory
//! in reach of its locks.

use super::errno::{EFAULT, EINVAL, ENOTTY, EOPNOTSUPP};
use super::userptr::{copy_from_user, copy_to_user, read_user_bytes, write_user_bytes};
use super::SyscallResult;
use crate::net::interface::{Name, IFNAMSIZ};
use crate::net::{control, ethtool, genetlink, netdevice};
use crate::process::privilege::{allowed, require, Operation};
use crate::socket::object::{Socket, SocketProto};
use crate::socket::owner::{self, Target};
use crate::task::thread::current_pid_ns;
use alloc::sync::Arc;

const FIOSETOWN: u64 = 0x8901;
const SIOCSPGRP: u64 = 0x8902;
const FIOGETOWN: u64 = 0x8903;
const SIOCGPGRP: u64 = 0x8904;
const SIOCATMARK: u64 = 0x8905;

/// `struct ifconf`: a buffer length, and the buffer's address.
#[repr(C)]
#[derive(Clone, Copy)]
struct IfConf {
    len: i32,
    buffer: u64,
}

/// Carry out `request` on a socket.
pub fn dispatch(socket: &Arc<Socket>, request: u64, arg: u64) -> SyscallResult {
    match handle(socket, request, arg) {
        Ok(()) => SyscallResult::Ok(0),
        Err(errno) => SyscallResult::Err(errno),
    }
}

fn handle(socket: &Arc<Socket>, request: u64, arg: u64) -> Result<(), u64> {
    let errno = |errno: i32| errno as u64;
    let inet = !matches!(socket.proto, SocketProto::Unix(_));
    // Requests outside the sockets' range belong to some other device.
    if request & !0xff != 0x8900 || (!inet && netdevice::inet_only(request)) {
        return Err(ENOTTY as u64);
    }
    if netdevice::privileged(request) {
        require(Operation::NetAdmin)?;
    }
    match request {
        SIOCATMARK => {
            let at_mark = socket.ops().at_mark(socket).map_err(errno)?;
            copy_to_user(arg as *mut i32, &i32::from(at_mark))
        }
        FIOSETOWN | SIOCSPGRP => {
            let target = Target::from_int(copy_from_user(arg as *const i32)?, &current_pid_ns()).map_err(errno)?;
            owner::set(socket, target).map_err(errno)
        }
        FIOGETOWN | SIOCGPGRP => {
            copy_to_user(arg as *mut i32, &Target::to_int(socket.common.owner(), &current_pid_ns()))
        }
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
        netdevice::SIOCETHTOOL => device_call(arg),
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

/// SIOCETHTOOL: `ifr_data` points to a record that starts with the number of the call.
fn device_call(arg: u64) -> Result<(), u64> {
    let errno = |errno: i32| errno as u64;
    let ifreq: [u8; netdevice::IFREQ_SIZE] = copy_from_user(arg as *const _)?;
    let (name, data) = ifreq.split_at(IFNAMSIZ);
    let name: Name = name.try_into().map_err(|_| EINVAL as u64)?;
    let record = u64::from_ne_bytes(*data.first_chunk().ok_or(EINVAL as u64)?);
    let at = |offset: usize| record.checked_add(offset as u64).ok_or(EFAULT as u64);
    genetlink::there_is(&name).map_err(errno)?;
    let number: u32 = copy_from_user(record as *const u32)?;
    let mut head = [0; ethtool::Call::HEAD];
    let len = ethtool::Call::head(number).map_err(errno)?;
    read_user_bytes(head.as_mut_ptr(), record, len)?;
    // What it was a moment ago, whatever another thread wrote there since.
    head[..4].copy_from_slice(&number.to_ne_bytes());
    let answer = genetlink::call(&name, ethtool::Call::read(&head).map_err(errno)?).map_err(errno)?;
    write_user_bytes(at(answer.at)?, answer.bytes.as_ptr(), answer.bytes.len())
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

crate::syscall::plain_data::plain_data! {
    IfConf { len, buffer }
}
