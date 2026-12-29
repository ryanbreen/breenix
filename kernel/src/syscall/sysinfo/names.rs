//! sethostname(2), setdomainname(2) (getdomainname(2)): counted bytes,
//! EPERM for an unprivileged caller, EINVAL above the UTS field limit.
use crate::fs::procfs::sysctl::{Sys, NAME_MAX};
use crate::process::{namespaces::require_names, privilege::Operation};
use crate::syscall::{errno::EINVAL, userptr::read_user_bytes, SyscallResult};

fn set(key: Sys, ptr: u64, len: u64) -> Result<(), u64> {
    require_names(Operation::SetHostName)?;
    if len > NAME_MAX as u64 {
        return Err(EINVAL as u64);
    }
    let mut bytes = [0; NAME_MAX];
    read_user_bytes(bytes.as_mut_ptr(), ptr, len as usize)?;
    key.set_name(&bytes[..len as usize])
}

pub fn sys_sethostname(ptr: u64, len: u64) -> SyscallResult {
    match set(Sys::Hostname, ptr, len) {
        Ok(()) => SyscallResult::Ok(0),
        Err(e) => SyscallResult::Err(e),
    }
}

pub fn sys_setdomainname(ptr: u64, len: u64) -> SyscallResult {
    match set(Sys::Domainname, ptr, len) {
        Ok(()) => SyscallResult::Ok(0),
        Err(e) => SyscallResult::Err(e),
    }
}
