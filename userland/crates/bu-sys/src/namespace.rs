//! Namespaces: unshare(2), setns(2), the ioctl_ns(2) relations, and process
//! descriptors (pidfd_open(2) and pidfd_getfd(2)), for unshare, nsenter,
//! lsns, and getino.
//!
//! The flags and requests are the rust-lang libc crate's `CLONE_NEW*` and
//! `NS_GET_*` constants. A host without these calls answers ENOSYS, or
//! ENOTTY for a request.
use crate::calls::{call, ioctl, number, shared};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
};

pub const NEWTIME: u32 = 0x0000_0080;
pub const NEWNS: u32 = 0x0002_0000;
pub const NEWCGROUP: u32 = 0x0200_0000;
pub const NEWUTS: u32 = 0x0400_0000;
pub const NEWIPC: u32 = 0x0800_0000;
pub const NEWUSER: u32 = 0x1000_0000;
pub const NEWPID: u32 = 0x2000_0000;
pub const NEWNET: u32 = 0x4000_0000;

/// Leave the namespaces `flags` names for new ones: unshare(2).
pub fn unshare(flags: u32) -> io::Result<()> {
    // SAFETY: the call takes a flag word and no pointer. The command runs one
    // thread, so no other thread sees a different namespace. Std has no
    // namespace calls.
    unsafe { call(number::UNSHARE, [flags as usize, 0, 0, 0, 0, 0]) }.map(drop)
}

/// Join the namespace a descriptor refers to, or the namespaces of a process
/// descriptor that `flags` names: setns(2).
pub fn setns(file: BorrowedFd<'_>, flags: u32) -> io::Result<()> {
    // SAFETY: the call takes a live descriptor and a flag word, no pointer.
    // Std has no namespace calls.
    unsafe { call(number::SETNS, [file.as_raw_fd() as usize, flags as usize, 0, 0, 0, 0]) }.map(drop)
}

/// Own the descriptor a call returned.
fn descriptor(fd: usize) -> OwnedFd {
    // SAFETY: each caller passes the number a successful call has just
    // returned as a new descriptor, so nothing else owns it.
    unsafe { OwnedFd::from_raw_fd(fd as i32) }
}

/// A descriptor for a process, closed on exec: pidfd_open(2).
pub fn open_process(pid: i32) -> io::Result<OwnedFd> {
    // SAFETY: the call takes a process ID and a flag word, no pointer. Std
    // has no process descriptors.
    unsafe { call(shared::PIDFD_OPEN, [pid as usize, 0, 0, 0, 0, 0]) }.map(descriptor)
}

/// A copy of another process's descriptor, closed on exec: pidfd_getfd(2).
pub fn take_descriptor(process: BorrowedFd<'_>, fd: i32) -> io::Result<OwnedFd> {
    let args = [process.as_raw_fd() as usize, fd as usize, 0, 0, 0, 0];
    // SAFETY: the call takes a live descriptor and two integers, no pointer.
    unsafe { call(shared::PIDFD_GETFD, args) }.map(descriptor)
}

/// The type of the filesystem that holds an open file: fstatfs(2) `f_type`.
pub fn filesystem_type(file: BorrowedFd<'_>) -> io::Result<u64> {
    // struct statfs is 120 bytes on both LP64 architectures, and its first
    // word is f_type.
    let mut record = [0u64; 15];
    let args = [file.as_raw_fd() as usize, record.as_mut_ptr() as usize, 0, 0, 0, 0];
    // SAFETY: the call writes one 120-byte record to the live array, which is
    // that long. Std has no statfs.
    unsafe { call(number::FSTATFS, args) }?;
    Ok(record[0])
}

/// The magic number of the filesystem that holds process descriptors
/// (`stat -f -c %t` on a pidfd, "PIDF" in ASCII).
pub const PIDFS_MAGIC: u64 = 0x5049_4446;

// `_IO(0xb7, 1)` to `_IO(0xb7, 4)`.
const NS_GET_USERNS: usize = 0xb701;
const NS_GET_PARENT: usize = 0xb702;
const NS_GET_NSTYPE: usize = 0xb703;
const NS_GET_OWNER_UID: usize = 0xb704;

/// The user namespace that owns this namespace: ioctl_ns(2) NS_GET_USERNS.
pub fn owner(file: &File) -> io::Result<File> {
    // SAFETY: the request takes no argument and returns a new descriptor.
    let fd = unsafe { ioctl(file.as_fd(), NS_GET_USERNS, 0) }?;
    Ok(descriptor(fd).into())
}

/// The parent of a user or PID namespace: ioctl_ns(2) NS_GET_PARENT.
pub fn parent(file: &File) -> io::Result<File> {
    // SAFETY: the request takes no argument and returns a new descriptor.
    let fd = unsafe { ioctl(file.as_fd(), NS_GET_PARENT, 0) }?;
    Ok(descriptor(fd).into())
}

/// The `NEW*` flag of a namespace: ioctl_ns(2) NS_GET_NSTYPE.
pub fn kind(file: &File) -> io::Result<u32> {
    // SAFETY: the request takes no argument and returns an integer.
    unsafe { ioctl(file.as_fd(), NS_GET_NSTYPE, 0) }.map(|flag| flag as u32)
}

/// The user who created a user namespace: ioctl_ns(2) NS_GET_OWNER_UID.
pub fn owner_uid(file: &File) -> io::Result<u32> {
    let mut uid = 0u32;
    // SAFETY: the request writes one uid_t to the live local.
    unsafe { ioctl(file.as_fd(), NS_GET_OWNER_UID, &mut uid as *mut u32 as usize) }?;
    Ok(uid)
}

/// The network namespace of a socket: SIOCGSKNS, for a caller that may
/// administer that namespace.
pub fn socket_network(socket: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    // The rust-lang libc crate's SIOCGSKNS.
    const SIOCGSKNS: usize = 0x894c;
    // SAFETY: the request takes no argument and returns a new descriptor.
    unsafe { ioctl(socket, SIOCGSKNS, 0) }.map(descriptor)
}

/// The number this network namespace knows another one by, or None when it has
/// none: rtnetlink(7) RTM_GETNSID.
pub fn network_id(file: &File) -> io::Result<Option<u32>> {
    // The libc crate's AF_NETLINK, SOCK_RAW with SOCK_CLOEXEC, and
    // NETLINK_ROUTE. All are zero-extended, so no sign reaches the call.
    let args = [16, 3 | 0o2_000_000, 0, 0, 0, 0];
    // SAFETY: the call takes three integers and returns a new descriptor.
    // Std has no netlink sockets.
    let mut socket: File = unsafe { call(number::SOCKET, args) }.map(descriptor)?.into();
    // struct nlmsghdr (length, RTM_GETNSID with NLM_F_REQUEST, sequence, and
    // port), struct rtgenmsg padded to a word, and a NETNSA_FD attribute.
    let words = [28, 90 | 1 << 16, 1, 0, 0, 8 | 3 << 16, file.as_raw_fd() as u32];
    socket.write_all(&words.map(u32::to_ne_bytes).concat())?;
    let mut reply = [0; 256];
    let length = socket.read(&mut reply)?;
    let word = |at: usize| u32::from_ne_bytes([reply[at], reply[at + 1], reply[at + 2], reply[at + 3]]);
    // RTM_NEWNSID with a NETNSA_NSID attribute. Anything else is a refusal.
    if length < 28 || word(4) & 0xffff != 88 || word(20) >> 16 != 1 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(i32::from_ne_bytes(word(24).to_ne_bytes()).try_into().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The calls that need no privilege, on this test process alone.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_knows_its_own_namespaces() {
        let uts = File::open("/proc/self/ns/uts").unwrap();
        assert_eq!(kind(&uts).unwrap(), NEWUTS);
        let user = File::open("/proc/self/ns/user").unwrap();
        assert_eq!(kind(&user).unwrap(), NEWUSER);
        assert_eq!(parent(&uts).unwrap_err().raw_os_error(), Some(22));
        let own = open_process(std::process::id() as i32).unwrap();
        assert!(filesystem_type(own.as_fd()).is_ok());
        // A namespace has no number for itself until something asks for one.
        network_id(&File::open("/proc/self/ns/net").unwrap()).unwrap();
        assert!(network_id(&uts).is_err());
        assert_eq!(kind(&File::open("/proc/self/status").unwrap()).unwrap_err().raw_os_error(), Some(25));
    }

    #[cfg(not(any(target_os = "linux", target_os = "breenix")))]
    #[test]
    fn other_hosts_refuse() {
        assert_eq!(unshare(NEWUTS).unwrap_err().raw_os_error(), Some(78));
        assert_eq!(open_process(1).unwrap_err().raw_os_error(), Some(78));
        assert_eq!(owner(&File::open("/dev/null").unwrap()).unwrap_err().raw_os_error(), Some(25));
    }
}
