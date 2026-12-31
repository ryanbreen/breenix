//! Socket system calls.
//!
//! Each call resolves its descriptor to the socket under PROCESS_MANAGER and
//! releases PM before calling the protocol (`socket::object::ProtoOps`). This
//! layer owns everything that touches the caller: user memory goes through
//! `socket::addr` and `userptr`, SIGPIPE is raised here on EPIPE unless
//! MSG_NOSIGNAL is set (write always raises it), and a pending SO_ERROR is
//! reported before a fresh send or receive.

use alloc::sync::Arc;
use alloc::vec::Vec;

use super::errno::{
    EAFNOSUPPORT, EAGAIN, EBADF, EFAULT, EINTR, EINVAL, EMFILE, EMSGSIZE, ENOBUFS, ENOMEM,
    EOPNOTSUPP, EPIPE, EPROTONOSUPPORT, ESOCKTNOSUPPORT, ESRCH, RESTART_CALL,
};
use super::{userptr, SyscallResult};
use crate::ipc::fd::{flags, status_flags, FdKind, FdTableInner, FileDescriptor};
use crate::memory::oom::with_memory;
use crate::task::process_task::close_extracted_fd;
use crate::socket::addr::{read_sockaddr, write_sockaddr, SockAddr};
use crate::socket::object::{
    caller_ucred, named_ucred, socket_from_fd, OptBuf, RecvMsg, SendMsg, Socket, SocketProto, UCred,
};
use crate::socket::{control::{Control6, ControlList, PktInfo, PktInfo6}, datagram::MSG_ERRQUEUE};
use crate::socket::netlink::{self, AF_NETLINK};
use crate::socket::{filter, icmp, icmp6, opts, tcp::TcpSock, udp::UdpSock, unix::UnixSock};

const AF_UNIX: u16 = 1;
const AF_INET: u16 = 2;
const AF_INET6: u16 = 10;
/// The libc crate's AF_PACKET (packet(7)).
const AF_PACKET: u16 = 17;
/// Linux's AF_MAX (NPROTO): a family at or past it is EAFNOSUPPORT.
const AF_MAX: i32 = 46;
const SOCK_STREAM: u16 = 1;
const SOCK_DGRAM: u16 = 2;
const SOCK_RAW: u16 = 3;
/// Linux's SOCK_MAX: a type at or past it is EINVAL.
const SOCK_MAX: u16 = 11;
const SOCK_TYPE_MASK: u32 = 0xf;
const SOCK_NONBLOCK: u32 = 0o4000;
const SOCK_CLOEXEC: u32 = 0o2000000;
const IPPROTO_ICMP: i32 = 1;
const IPPROTO_TCP: i32 = 6;
const IPPROTO_UDP: i32 = 17;
const IPPROTO_ICMPV6: i32 = 58;
/// Linux's IPPROTO_MAX: an AF_INET protocol outside 0..IPPROTO_MAX is EINVAL.
const IPPROTO_MAX: i32 = 263;
/// PF_UNIX, which Linux accepts as AF_UNIX's protocol.
const PROTO_UNIX: i32 = 1;
/// Linux's sizeof(struct sockaddr_storage): sendmsg clamps msg_namelen to it.
const SOCKADDR_STORAGE: u32 = 128;

const MSG_PEEK: u32 = 0x2;
const MSG_OOB: u32 = 0x1;
const MSG_CTRUNC: u32 = 0x8;
const MSG_DONTWAIT: u32 = 0x40;
const MSG_WAITALL: u32 = 0x100;
const MSG_WAITFORONE: u32 = 0x1_0000;
const MSG_NOSIGNAL: u32 = 0x4000;
const MSG_FASTOPEN: u32 = 0x2000_0000;
const MSG_CMSG_CLOEXEC: u32 = 0x4000_0000;

const SOL_SOCKET: i32 = 1;
const SCM_RIGHTS: i32 = 1;
const SCM_CREDENTIALS: i32 = 2;
/// `struct ucred`: a process, a user, and a group (unix(7)).
const UCRED_SIZE: usize = 12;
/// Linux's SCM_MAX_FD: descriptors one SCM_RIGHTS message may carry.
const SCM_MAX_FD: usize = 253;
/// Linux's net.core.optmem_max: the largest control buffer sendmsg reads.
const CONTROL_MAX: usize = 20_480;
/// Linux's UIO_MAXIOV.
const IOV_MAX: u64 = 1024;
/// Linux's net.core.somaxconn: the cap on a listen backlog.
pub(crate) const SOMAXCONN: i32 = 4096;
/// The most bytes one protocol send or receive moves through the kernel. A
/// stream send moves a longer buffer in pieces of this size and a stream
/// receive returns a short count; a datagram or record longer than this is
/// EMSGSIZE (longer than UDP's limit, and than an AF_UNIX send buffer).
const MAX_IO: usize = 256 * 1024;
/// The most of a netlink message, whose socket may have a buffer as large: a
/// change of the firewall's rules is one message.
const MAX_NETLINK: usize = 4 << 20;

const CMSG_HDR: usize = 16;

fn cmsg_align(len: usize) -> usize {
    (len + 7) & !7
}

fn to_result(result: Result<u64, i32>) -> SyscallResult {
    match result {
        Ok(value) => SyscallResult::Ok(value),
        Err(errno) => SyscallResult::Err(errno as u64),
    }
}

fn user(result: Result<(), u64>) -> Result<(), i32> {
    result.map_err(|errno| errno as i32)
}

/// Reset the timer quantum after a blocking wait (architecture-specific).
#[cfg(feature = "boot_tests")]
#[inline(always)]
fn reset_quantum() {
    #[cfg(target_arch = "x86_64")]
    crate::interrupts::timer::reset_quantum();
    #[cfg(target_arch = "aarch64")]
    crate::arch_impl::aarch64::timer_interrupt::reset_quantum();
}

/// Test hook to verify reset_quantum wiring on ARM64.
#[cfg(feature = "boot_tests")]
pub fn test_reset_quantum_hook() {
    reset_quantum();
}

/// Run `f` on the caller's descriptor table, under PROCESS_MANAGER.
fn with_table<R>(f: impl FnOnce(&mut FdTableInner) -> R) -> Result<R, i32> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let mut guard = crate::process::manager();
    let manager = guard.as_mut().ok_or(ESRCH)?;
    let (_, process) = manager.find_process_by_thread_mut(tid).ok_or(ESRCH)?;
    Ok(f(&mut process.fd_table))
}

/// Hold up to `count` free descriptor slots, stopping at the first that
/// cannot be held. A call holds its slots before anything it cannot undo,
/// and installs into them once nothing else can fail. The second value is
/// why the slots stopped short (EMFILE), 0 when all were held. Allocation
/// failure rolls back the entire prefix and returns ENOMEM.
fn hold_prefix(count: usize) -> Result<(Vec<i32>, i32), i32> {
    let mut slots = Vec::new();
    if count == 0 {
        return Ok((slots, 0));
    }
    slots.try_reserve_exact(count).map_err(|_| ENOMEM)?;
    let stopped = with_table(|table| {
        while slots.len() < count {
            match table.try_reserve_slot() {
                Ok(fd) => super::staging::push_reserved(&mut slots, fd),
                Err(EMFILE) => return Ok(EMFILE),
                Err(errno) => {
                    for fd in slots.drain(..) {
                        table.release_reserved(fd);
                    }
                    return Err(errno);
                }
            }
        }
        Ok(0)
    })??;
    Ok((slots, stopped))
}

/// A step of a call on `sk` that waits for memory if `sk` is of AF_UNIX. Those say
/// ENOMEM and ENOBUFS only while they have changed nothing. TCP waits by itself
/// (`socket::tcp`), and of the others that is not known: their errors stand.
fn unix_step<T>(sk: &Socket, mut step: impl FnMut() -> Result<T, i32>) -> Result<T, i32> {
    if sk.family == AF_UNIX { with_memory(step) } else { step() }
}

/// Hold `count` slots, all or none.
fn hold(count: usize) -> Result<Vec<i32>, i32> {
    let (slots, stopped) = hold_prefix(count)?;
    if stopped != 0 {
        unhold(&slots);
        return Err(stopped);
    }
    Ok(slots)
}

/// Give back held slots a call no longer needs.
fn unhold(slots: &[i32]) {
    if slots.is_empty() {
        return;
    }
    let _ = with_table(|table| {
        for fd in slots {
            table.release_reserved(*fd);
        }
    });
}

/// Install `entries` in held `slots`, pairwise, and return how many were
/// installed: those are `slots`' first ones. A held slot is this call's
/// alone, so the refusal it can meet is a marked thread's
/// (`ipc::fd::refuse_marked_installer`), which gives that slot back
/// (`FdTableInner::install_held`); the slots past it are given back here.
/// Those slots are not this call's to close. An entry left over (refused,
/// or the process is gone) is closed.
fn install(slots: &[i32], entries: impl IntoIterator<Item = FileDescriptor>) -> usize {
    let mut entries = entries.into_iter();
    let mut rejected = None;
    let mut installed = 0;
    let _ = with_table(|table| {
        for (index, fd) in slots.iter().enumerate() {
            let Some(entry) = entries.next() else {
                break;
            };
            if let Err(entry) = table.install_held(*fd, entry) {
                rejected = Some(entry);
                for fd in &slots[index + 1..] {
                    table.release_reserved(*fd);
                }
                break;
            }
            installed += 1;
        }
    });
    discard_rights(rejected.into_iter().chain(entries));
    installed
}

/// `install` for a call that reports the slots it holds: EINTR when fewer
/// were installed, for a thread exec's kill marked (SIGKILL is pending, so
/// its caller does not see the result) or a process that is gone.
fn install_all(slots: &[i32], entries: impl IntoIterator<Item = FileDescriptor>) -> Result<(), i32> {
    if install(slots, entries) < slots.len() {
        return Err(EINTR);
    }
    Ok(())
}

fn socket_entry(socket: Arc<Socket>, cloexec: bool, nonblock: bool) -> Result<FileDescriptor, i32> {
    FileDescriptor::try_with_flags(
        FdKind::Socket(socket),
        if cloexec { flags::FD_CLOEXEC } else { 0 },
        if nonblock {
            status_flags::O_NONBLOCK
        } else {
            0
        },
    )
}

/// Close descriptors that never reached a table (SCM_RIGHTS that were not
/// delivered) the way a close of an extracted descriptor closes them, so
/// pipe, FIFO and PTY reference counts drop with them. Allocates nothing.
fn discard_rights(rights: impl IntoIterator<Item = FileDescriptor>) {
    for right in rights {
        close_extracted_fd(right);
    }
}

/// The family, type and protocol a new socket gets, with Linux's checks in
/// Linux's order: the family's range (EAFNOSUPPORT), the type's (EINVAL),
/// then the family's own checks. AF_INET has raw sockets for each protocol
/// (raw(7)) and ICMP datagram sockets (icmp(7)), which `icmp::open` admits
/// callers to. AF_INET6 is alike (ipv6(7)), but its raw sockets are for the
/// protocols that `icmp6::raw_protocol` allows. AF_UNIX takes SOCK_RAW as
/// SOCK_DGRAM.
fn check_kind(family: i32, kind: u16, protocol: i32) -> Result<(u16, u16, u16), i32> {
    if !(0..AF_MAX).contains(&family) {
        return Err(EAFNOSUPPORT);
    }
    if kind >= SOCK_MAX {
        return Err(EINVAL);
    }
    match family as u16 {
        family @ (AF_INET | AF_INET6) => {
            if !(0..IPPROTO_MAX).contains(&protocol) {
                return Err(EINVAL);
            }
            let icmp = if family == AF_INET { IPPROTO_ICMP } else { IPPROTO_ICMPV6 };
            let want = match kind {
                SOCK_STREAM => IPPROTO_TCP,
                SOCK_DGRAM if protocol == icmp => icmp,
                SOCK_DGRAM => IPPROTO_UDP,
                // raw(7): a raw socket names its protocol, which 0 does not.
                SOCK_RAW if protocol == 0 => return Err(EPROTONOSUPPORT),
                SOCK_RAW if family == AF_INET && protocol <= 255 => protocol,
                SOCK_RAW if family == AF_INET6 && icmp6::raw_protocol(protocol) => protocol,
                SOCK_RAW => icmp,
                _ => return Err(ESOCKTNOSUPPORT),
            };
            if protocol != 0 && protocol != want {
                return Err(EPROTONOSUPPORT);
            }
            Ok((family, kind, want as u16))
        }
        AF_UNIX => {
            if protocol != 0 && protocol != PROTO_UNIX {
                return Err(EPROTONOSUPPORT);
            }
            let kind = if kind == SOCK_RAW { SOCK_DGRAM } else { kind };
            if !UnixSock::supports_kind(kind) {
                return Err(ESOCKTNOSUPPORT);
            }
            Ok((AF_UNIX, kind, 0))
        }
        // packet(7): SOCK_RAW and SOCK_DGRAM, as Linux answered SOCK_STREAM
        // and SOCK_SEQPACKET with ESOCKTNOSUPPORT. The protocol is an
        // ethertype in network order, so it fits 16 bits (else EINVAL).
        AF_PACKET => {
            if kind != SOCK_RAW && kind != SOCK_DGRAM {
                return Err(ESOCKTNOSUPPORT);
            }
            let protocol = u16::try_from(protocol).map_err(|_| EINVAL)?;
            Ok((AF_PACKET, kind, protocol))
        }
        // netlink(7): of either type, which are alike.
        AF_NETLINK => {
            if kind != SOCK_RAW && kind != SOCK_DGRAM {
                return Err(ESOCKTNOSUPPORT);
            }
            if !netlink::has_protocol(protocol) {
                return Err(EPROTONOSUPPORT);
            }
            Ok((AF_NETLINK, kind, protocol as u16))
        }
        _ => Err(EAFNOSUPPORT),
    }
}

/// The socket a new descriptor gets for `family`, `kind` and `protocol`.
fn create(family: i32, kind: u16, protocol: i32) -> Result<Arc<Socket>, i32> {
    let (family, kind, protocol) = check_kind(family, kind, protocol)?;
    match (family, kind) {
        (AF_INET | AF_INET6, SOCK_STREAM) => {
            Socket::new(family, SOCK_STREAM, protocol, SocketProto::Tcp(TcpSock::new()))
        }
        (AF_INET, SOCK_RAW) => icmp::open(kind, protocol),
        (AF_INET, _) if i32::from(protocol) == IPPROTO_ICMP => icmp::open(kind, protocol),
        (AF_INET6, SOCK_RAW) => icmp6::open_raw(protocol),
        (AF_INET6, _) if i32::from(protocol) == IPPROTO_ICMPV6 => icmp6::open(),
        (AF_INET | AF_INET6, _) => {
            Socket::new(family, SOCK_DGRAM, protocol, SocketProto::Udp(UdpSock::new()?))
        }
        (AF_PACKET, _) => crate::socket::packet::open(kind, protocol),
        (AF_NETLINK, _) => netlink::open(kind, protocol),
        _ => Socket::new(AF_UNIX, kind, 0, SocketProto::Unix(UnixSock::new(kind))),
    }
}

/// Split socket()'s type argument, an int, into the type and the
/// SOCK_NONBLOCK and SOCK_CLOEXEC flags; any other flag is EINVAL.
fn split_type(sock_type: u64) -> Result<(u16, bool, bool), i32> {
    let sock_type = sock_type as u32;
    let extra = sock_type & !SOCK_TYPE_MASK;
    if extra & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
        return Err(EINVAL);
    }
    Ok((
        (sock_type & SOCK_TYPE_MASK) as u16,
        extra & SOCK_NONBLOCK != 0,
        extra & SOCK_CLOEXEC != 0,
    ))
}

/// An int argument: the low 32 bits of the register, as Linux reads it.
fn int_arg(value: u64) -> i32 {
    value as u32 as i32
}

/// socket(domain, type, protocol)
pub fn sys_socket(domain: u64, sock_type: u64, protocol: u64) -> SyscallResult {
    to_result((|| {
        let (kind, nonblock, cloexec) = split_type(sock_type)?;
        let socket = create(int_arg(domain), kind, int_arg(protocol))?;
        let entry = socket_entry(socket, cloexec, nonblock)?;
        let slots = hold(1)?;
        install_all(&slots, [entry])?;
        Ok(slots[0] as u64)
    })())
}

/// socketpair(domain, type, protocol, sv). Only AF_UNIX makes pairs; Linux
/// gives AF_INET EOPNOTSUPP once its type and protocol check out. The
/// descriptors are installed only once sv holds their numbers.
pub fn sys_socketpair(domain: u64, sock_type: u64, protocol: u64, sv_ptr: u64) -> SyscallResult {
    to_result((|| {
        let (kind, nonblock, cloexec) = split_type(sock_type)?;
        let (family, kind, _) = check_kind(int_arg(domain), kind, int_arg(protocol))?;
        if family != AF_UNIX {
            return Err(EOPNOTSUPP);
        }
        if sv_ptr == 0 {
            return Err(EFAULT);
        }
        let (a, b) = UnixSock::new_pair(kind, caller_ucred())?;
        let first = socket_entry(a, cloexec, nonblock)?;
        let second = socket_entry(b, cloexec, nonblock)?;
        let slots = hold(2)?;
        let sv = [slots[0], slots[1]];
        // sv may be a copy-on-write page: write it with PM released.
        if let Err(errno) = userptr::copy_to_user(sv_ptr as *mut [i32; 2], &sv) {
            unhold(&slots);
            return Err(errno as i32);
        }
        install_all(&slots, [first, second])?;
        Ok(0)
    })())
}

/// Close descriptors this call installed before a later step failed, as
/// close(2) closes them: record locks, IPC close hooks, and pipe, FIFO and
/// PTY counts. Allocates nothing.
fn close_own(fds: &[i32]) {
    for fd in fds {
        let closed = with_table(|table| table.close(*fd).ok());
        let Ok(Some(entry)) = closed else {
            continue;
        };
        let owner = {
            let tid = crate::task::scheduler::current_thread_id();
            let guard = crate::process::manager();
            guard
                .as_ref()
                .zip(tid)
                .and_then(|(manager, tid)| manager.find_process_by_thread(tid))
                .map(|(_, process)| {
                    (
                        crate::ipc::object::close_owner(process.id, process.thread_group_id),
                        process.lock_owner.id(),
                    )
                })
        };
        if let Some((close_pid, lock_owner)) = owner {
            crate::fs::locks::release_closed(lock_owner, &entry.kind);
            if let FdKind::Ipc(object) = &entry.kind {
                object.on_close(close_pid);
            }
        }
        close_extracted_fd(entry);
    }
}

/// The length argument of bind, connect and sendto: Linux reads it as an
/// int, and a negative one is EINVAL.
fn addr_len(len: u64) -> Result<u32, i32> {
    let len = int_arg(len);
    if len < 0 {
        return Err(EINVAL);
    }
    Ok(len as u32)
}

/// bind(fd, addr, addrlen)
pub fn sys_bind(fd: u64, addr_ptr: u64, addrlen: u64) -> SyscallResult {
    to_result((|| {
        let (sk, _) = socket_from_fd(fd as i32)?;
        let addr = read_sockaddr(addr_ptr, addr_len(addrlen)?, sk.family)?;
        sk.ops().bind(&sk, &addr)?;
        Ok(0)
    })())
}

/// listen(fd, backlog). Linux caps the backlog at somaxconn, and reads a
/// negative one as unsigned, so it is capped too.
pub fn sys_listen(fd: u64, backlog: u64) -> SyscallResult {
    to_result((|| {
        let (sk, _) = socket_from_fd(fd as i32)?;
        let backlog = backlog as i32;
        let backlog = if !(0..=SOMAXCONN).contains(&backlog) {
            SOMAXCONN
        } else {
            backlog
        };
        sk.ops().listen(&sk, backlog)?;
        sk.common.notify();
        Ok(0)
    })())
}

/// accept(fd, addr, addrlen)
pub fn sys_accept(fd: u64, addr_ptr: u64, addrlen_ptr: u64) -> SyscallResult {
    sys_accept4(fd, addr_ptr, addrlen_ptr, 0)
}

/// accept4(fd, addr, addrlen, flags). SOCK_NONBLOCK and SOCK_CLOEXEC apply to
/// the new descriptor, which inherits neither from the listener (Linux).
pub fn sys_accept4(fd: u64, addr_ptr: u64, addrlen_ptr: u64, accept_flags: u64) -> SyscallResult {
    to_result((|| {
        if (accept_flags as u32) & !(SOCK_NONBLOCK | SOCK_CLOEXEC) != 0 {
            return Err(EINVAL);
        }
        let accept_flags = accept_flags as u32;
        let (sk, status) = socket_from_fd(fd as i32)?;
        let nonblock = status & status_flags::O_NONBLOCK != 0;
        // Prepare both the slot and its description before dequeuing a connection.
        let prepared =
            with_memory(|| FileDescriptor::prepare_open(status_flags::O_RDWR | accept_flags))
                .map_err(|errno| errno as i32)?;
        let slots = with_memory(|| hold(1))?;
        let accepted = unix_step(&sk, || sk.ops().accept(&sk, nonblock)).and_then(|(socket, peer)| {
            let entry = prepared.finish(FdKind::Socket(socket));
            if addr_ptr != 0 {
                // A peer address the caller cannot take fails the call, and
                // the new socket goes with it.
                write_sockaddr(&peer, addr_ptr, addrlen_ptr)?;
            }
            Ok(entry)
        });
        match accepted {
            Ok(entry) => {
                install_all(&slots, [entry])?;
                Ok(slots[0] as u64)
            }
            Err(errno) => {
                unhold(&slots);
                Err(errno)
            }
        }
    })())
}

/// connect(fd, addr, addrlen)
pub fn sys_connect(fd: u64, addr_ptr: u64, addrlen: u64) -> SyscallResult {
    let result = (|| {
        let (sk, status) = socket_from_fd(fd as i32)?;
        let addr = read_sockaddr(addr_ptr, addr_len(addrlen)?, sk.family)?;
        let nonblock = status & status_flags::O_NONBLOCK != 0;
        unix_step(&sk, || sk.ops().connect(&sk, &addr, nonblock))?;
        Ok(0)
    })();
    // A TCP socket can owe its outcome to a connect that is made once more
    // (`socket::tcp`). That call ends here even if it did not get to the socket.
    if result != Err(RESTART_CALL) {
        if let Some(thread) = crate::task::thread::current_thread_signals() {
            thread.end_call();
        }
    }
    to_result(result)
}

/// shutdown(fd, how)
pub fn sys_shutdown(fd: u64, how: u64) -> SyscallResult {
    let how = int_arg(how) as u32;
    to_result((|| {
        let (sk, _) = socket_from_fd(fd as i32)?;
        if how > 2 {
            return Err(EINVAL);
        }
        sk.ops().shutdown(&sk, how as u8)?;
        sk.common.set_shut(how as u8);
        sk.common.notify();
        Ok(0)
    })())
}

/// getsockname(fd, addr, addrlen)
pub fn sys_getsockname(fd: u64, addr_ptr: u64, addrlen_ptr: u64) -> SyscallResult {
    to_result((|| {
        let (sk, _) = socket_from_fd(fd as i32)?;
        write_sockaddr(&sk.ops().try_local_name(&sk)?, addr_ptr, addrlen_ptr)?;
        Ok(0)
    })())
}

/// getpeername(fd, addr, addrlen)
pub fn sys_getpeername(fd: u64, addr_ptr: u64, addrlen_ptr: u64) -> SyscallResult {
    to_result((|| {
        let (sk, _) = socket_from_fd(fd as i32)?;
        let peer = sk.ops().peer_name(&sk)?;
        write_sockaddr(&peer, addr_ptr, addrlen_ptr)?;
        Ok(0)
    })())
}

/// setsockopt(fd, level, name, optval, optlen)
pub fn sys_setsockopt(fd: u64, level: u64, name: u64, optval: u64, optlen: u64) -> SyscallResult {
    to_result((|| {
        let (sk, _) = socket_from_fd(fd as i32)?;
        let len = optlen as u32 as i32;
        if len < 0 {
            return Err(EINVAL);
        }
        if let (opts::SOL_SOCKET, opts::SO_ATTACH_FILTER, SocketProto::Packet(sock)) =
            (level as i32, name as i32, &sk.proto)
        {
            return sock.attach(&filter_program(optval, len as usize)?).map(|()| 0);
        }
        if let (opts::IPPROTO_TCP, opts::TCP_MD5SIG | opts::TCP_MD5SIG_EXT, SocketProto::Tcp(sock)) =
            (level as i32, name as i32, &sk.proto)
        {
            let mut value = [0; crate::socket::tcp::KEY_VALUE];
            if (len as usize) < value.len() {
                return Err(EINVAL);
            }
            let set = user(userptr::read_user_bytes(value.as_mut_ptr(), optval, value.len()))
                .and_then(|()| sock.set_key(&sk, &value, name as i32 == opts::TCP_MD5SIG_EXT));
            crate::random::erase::wipe(&mut value);
            return set.map(|()| 0);
        }
        // Only the option's own bytes are read, so a value that ends at the
        // end of a page is never read past.
        let mut value = [0u8; OptBuf::MAX];
        // ipv6(7)'s options are IPv6 sockets'; to another they are unknown.
        let n = if level as i32 == opts::IPPROTO_IPV6 && sk.family != AF_INET6 {
            len as usize
        } else {
            opts::value_len(level as i32, name as i32, len as usize)
        }
        .min(value.len());
        user(userptr::read_user_bytes(value.as_mut_ptr(), optval, n))?;
        opts::setsockopt(&sk, level as i32, name as i32, &value[..n])?;
        Ok(0)
    })())
}

/// getsockopt(fd, level, name, optval, optlen). As on Linux, a value longer
/// than *optlen is truncated and *optlen is set to the bytes written, but see
/// `opts::told_len`.
pub fn sys_getsockopt(fd: u64, level: u64, name: u64, optval: u64, optlen: u64) -> SyscallResult {
    to_result((|| {
        let (sk, _) = socket_from_fd(fd as i32)?;
        let room: u32 = userptr::copy_from_user(optlen as *const u32).map_err(|e| e as i32)?;
        if (room as i32) < 0 {
            return Err(EINVAL);
        }
        if let (opts::IPPROTO_TCP, opts::TCP_INFO, SocketProto::Tcp(sock)) = (level as i32, name as i32, &sk.proto) {
            let info = sock.info(&sk);
            let n = info.len().min(room as usize);
            user(userptr::write_user_bytes(optval, info.as_ptr(), n))?;
            user(userptr::copy_to_user(optlen as *mut u32, &(n as u32)))?;
            return Ok(0);
        }
        let mut out = OptBuf::new();
        opts::getsockopt(&sk, level as i32, name as i32, &mut out)?;
        let n = opts::result_len(level as i32, name as i32, room as usize, out.len)?;
        let told = opts::told_len(level as i32, name as i32, n, out.len) as u32;
        user(userptr::write_user_bytes(optval, out.bytes.as_ptr(), n))?;
        user(userptr::copy_to_user(optlen as *mut u32, &told))?;
        Ok(0)
    })())
}

/// The instructions of a struct sock_fprog, a count and a pointer, at `ptr`.
fn filter_program(ptr: u64, len: usize) -> Result<Vec<u8>, i32> {
    if len != 16 {
        return Err(EINVAL);
    }
    let [count, program]: [u64; 2] = userptr::copy_from_user(ptr as *const [u64; 2]).map_err(|e| e as i32)?;
    // The count is the first two bytes, and what follows them is padding.
    let count = usize::from(count as u16);
    if count == 0 || count > filter::MAX {
        return Err(EINVAL);
    }
    copy_in(program, count * filter::INSTRUCTION)
}

/// Copy `len` bytes of user memory at `ptr` into a new kernel buffer.
fn copy_in(ptr: u64, len: usize) -> Result<Vec<u8>, i32> {
    let mut data = super::handlers::room(len).map_err(|errno| errno as i32)?;
    user(userptr::read_user_bytes(data.as_mut_ptr(), ptr, len))?;
    // SAFETY: the successful copy initialized the reserved bytes.
    unsafe { data.set_len(len) };
    Ok(data)
}

/// One protocol send: a pending error first; the descriptors the protocol
/// did not take are closed.
fn send_once(sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32> {
    let pending = sk.common.take_error();
    let result = if pending != 0 {
        Err(pending)
    } else if msg.rights.is_empty() {
        unix_step(sk, || sk.ops().sendmsg(sk, msg))
    } else {
        // The first try takes the descriptors.
        sk.ops().sendmsg(sk, msg)
    };
    discard_rights(core::mem::take(&mut msg.rights));
    result
}

/// SIGPIPE for a send that failed with EPIPE, unless MSG_NOSIGNAL.
fn sigpipe(result: Result<usize, i32>, flags: u32) -> Result<usize, i32> {
    if result == Err(EPIPE) && flags & MSG_NOSIGNAL == 0 {
        super::signal::raise_sigpipe();
    }
    result
}

/// A send of `len` bytes that `fill(offset, piece)` copies in. A stream
/// moves them in pieces of at most MAX_IO and returns the bytes sent once a
/// piece goes short or fails after earlier pieces went (Linux returns the
/// count, and raises no SIGPIPE, once anything was sent). A datagram or
/// record goes whole, and one longer than MAX_IO, or for netlink than the
/// socket's buffer, is EMSGSIZE. `control`
/// and `dest` go with the first piece, and the credentials with each, as a
/// reader can take any of them alone.
fn send_all(
    sk: &Arc<Socket>,
    len: usize,
    flags: u32,
    nonblock: bool,
    mut dest: Option<SockAddr>,
    control: impl FnOnce(&mut UCred) -> Result<SendControl, i32>,
    mut fill: impl FnMut(usize, &mut [u8]) -> Result<(), i32>,
) -> Result<usize, i32> {
    if let SocketProto::Tcp(tcp) = &sk.proto {
        let mut nobody = UCred::NONE;
        discard_rights(control(&mut nobody)?.rights);
        // tcp(7): Fast Open is off (`socket::opts::TCP_FASTOPEN`).
        if flags & MSG_FASTOPEN != 0 {
            return Err(EOPNOTSUPP);
        }
        let pending = sk.common.take_error();
        let result = if pending == 0 {
            // An error says that nothing was sent.
            with_memory(|| tcp.send_user(sk, len, flags, nonblock, &mut fill))
        } else {
            Err(pending)
        };
        return sigpipe(result, flags);
    }
    let most = match sk.proto {
        SocketProto::Netlink(_) => sk.common.sndbuf().clamp(MAX_IO, MAX_NETLINK),
        _ => MAX_IO,
    };
    if sk.kind != SOCK_STREAM && len > most {
        return Err(EMSGSIZE);
    }
    let mut piece = super::handlers::zeros(len.min(most)).map_err(|errno| errno as i32)?;
    let mut cred = send_cred(sk);
    let mut control = Some(control);
    let mut sent = 0;
    loop {
        let take = (len - sent).min(most);
        let piece = &mut piece[..take];
        let result = fill(sent, piece).and_then(|()| {
            let control = match control.take() {
                Some(prepare) => prepare(&mut cred)?,
                None => SendControl::default(),
            };
            let mut msg = SendMsg {
                data: piece,
                dest: dest.take(),
                flags,
                nonblock,
                rights: control.rights,
                cred: cred.clone(),
                info: control.info,
                control6: control.control6,
            };
            send_once(sk, &mut msg)
        });
        match result {
            Ok(n) => {
                sent += n;
                if n < take || sent == len {
                    return Ok(sent);
                }
            }
            Err(_) if sent > 0 => return Ok(sent),
            Err(errno) => return sigpipe(Err(errno), flags),
        }
    }
}

fn receive_bytes(
    sk: &Arc<Socket>,
    msg: &mut RecvMsg,
    deliver: &mut dyn FnMut(usize, &[u8]) -> Result<(), i32>,
) -> Result<usize, i32> {
    if let SocketProto::Tcp(tcp) = &sk.proto {
        if msg.flags & (MSG_OOB | MSG_ERRQUEUE) == 0 && !sk.common.has_stash() {
            // An error says that nothing was received.
            return with_memory(|| tcp.recv_user(sk, msg.cap, msg.flags, msg.nonblock, &mut *deliver));
        }
    }
    receive(sk, msg, &mut |msg| deliver(0, &msg.data))
}

/// A receive into `msg` on `sk` that hands the message to `deliver`, the
/// copy to the caller. Stream bytes an earlier receive could not copy come
/// first, from the stash; bytes this one cannot copy go back there.
fn receive(
    sk: &Arc<Socket>,
    msg: &mut RecvMsg,
    deliver: &mut dyn FnMut(&mut RecvMsg) -> Result<(), i32>,
) -> Result<usize, i32> {
    // ip(7): TCP has no error queue, so this reads as an empty one does.
    if matches!(sk.proto, SocketProto::Tcp(_)) && msg.flags & MSG_ERRQUEUE != 0 {
        return Err(EAGAIN);
    }
    // The stash holds ordinary bytes, which are not what MSG_OOB asks TCP for.
    let urgent = matches!(sk.proto, SocketProto::Tcp(_)) && msg.flags & MSG_OOB != 0;
    if sk.kind == SOCK_STREAM && !urgent {
        let peek = msg.flags & MSG_PEEK != 0;
        if let Some(part) = sk.common.take_stash(msg.cap, peek) {
            let (data, rights) = part?;
            msg.data = data;
            msg.rights = rights;
            let received = msg.data.len();
            if let Err(errno) = deliver(msg) {
                if !peek {
                    let data = core::mem::take(&mut msg.data);
                    let rights = core::mem::take(&mut msg.rights);
                    if let Err((_, rights)) = sk.common.put_back(data, rights) {
                        // Without memory to rejoin them, the bytes are lost
                        // and the descriptors closed.
                        discard_rights(rights);
                    }
                }
                return Err(errno);
            }
            return Ok(received);
        }
    }
    // A datagram socket reports a pending error ahead of its queue, as Linux's
    // datagram receive does. A stream protocol reports it after the bytes
    // queued before it (TCP on a reset), so it is left to the protocol. The
    // error queue is read apart from both.
    if sk.kind != SOCK_STREAM && msg.flags & MSG_ERRQUEUE == 0 {
        let pending = sk.common.take_error();
        if pending != 0 {
            return Err(pending);
        }
    }
    let out_flags = msg.out_flags;
    unix_step(sk, || {
        (msg.out_flags, msg.from) = (out_flags, None);
        sk.ops().recvmsg_with(sk, msg, deliver)
    })
}

/// The identity a send carries: AF_UNIX's peers can ask for it.
fn send_cred(sk: &Socket) -> UCred {
    if sk.family == AF_UNIX {
        caller_ucred()
    } else {
        UCred::NONE
    }
}

fn is_nonblocking(status: u32, msg_flags: u32) -> bool {
    status & status_flags::O_NONBLOCK != 0 || msg_flags & MSG_DONTWAIT != 0
}

fn new_recv(cap: usize, flags: u32, nonblock: bool) -> RecvMsg {
    RecvMsg {
        cap: cap.min(MAX_IO),
        data: Vec::new(),
        flags,
        nonblock,
        out_flags: 0,
        from: None,
        rights: Vec::new(),
        cred: None,
        control: ControlList::new(),
    }
}

/// write(2) on a socket: a send with no flags, which always raises SIGPIPE
/// for EPIPE. Called with PM released.
pub(crate) fn socket_write(sk: &Arc<Socket>, data: &[u8], nonblock: bool) -> SyscallResult {
    to_result(
        send_all(sk, data.len(), 0, nonblock, None, |_| Ok(SendControl::default()), |at, piece| {
            piece.copy_from_slice(&data[at..at + piece.len()]);
            Ok(())
        })
        .map(|n| n as u64),
    )
}

/// A write of `len` bytes that `fill(offset, piece)` provides (sendfile).
pub(super) fn socket_send_from(
    sk: &Arc<Socket>,
    len: usize,
    nonblock: bool,
    fill: impl FnMut(usize, &mut [u8]) -> Result<(), i32>,
) -> Result<usize, i32> {
    send_all(sk, len, 0, nonblock, None, |_| Ok(SendControl::default()), fill)
}

/// Hand up to `count` bytes that a stream socket received to `deliver`, which takes
/// each piece whole or fails (splice). A piece that it refused stays in the socket.
pub(super) fn socket_receive_into(
    sk: &Arc<Socket>,
    count: usize,
    nonblock: bool,
    deliver: &mut dyn FnMut(&[u8]) -> Result<(), i32>,
) -> Result<usize, i32> {
    if sk.kind != SOCK_STREAM {
        return Err(EINVAL);
    }
    let mut msg = new_recv(count, 0, nonblock);
    let received = receive_bytes(sk, &mut msg, &mut |_, bytes| deliver(bytes));
    discard_rights(core::mem::take(&mut msg.rights));
    received
}

/// write(2) on a TCP socket, before creating a generic descriptor snapshot.
pub(crate) fn tcp_socket_write(
    sk: &Arc<Socket>,
    buf_ptr: u64,
    count: usize,
    nonblock: bool,
) -> SyscallResult {
    to_result(
        send_all(
            sk,
            count,
            0,
            nonblock,
            None,
            |_| Ok(SendControl::default()),
            |at, piece| {
                user(userptr::read_user_bytes(
                    piece.as_mut_ptr(),
                    buf_ptr + at as u64,
                    piece.len(),
                ))
            },
        )
        .map(|n| n as u64),
    )
}

/// read(2) on a socket: a receive with no flags. Called with PM released.
/// A read of zero bytes returns 0 at once, as Linux's sock_read_iter does.
pub(crate) fn socket_read(
    sk: &Arc<Socket>,
    buf_ptr: u64,
    count: usize,
    nonblock: bool,
) -> SyscallResult {
    if count == 0 {
        return SyscallResult::Ok(0);
    }
    to_result((|| {
        let mut msg = new_recv(count, 0, nonblock);
        let received = receive_bytes(sk, &mut msg, &mut |at, bytes| {
            user(userptr::write_user_bytes(buf_ptr + at as u64, bytes.as_ptr(), bytes.len()))
        });
        discard_rights(core::mem::take(&mut msg.rights));
        Ok(received? as u64)
    })())
}

/// sendto(fd, buf, len, flags, dest_addr, addrlen); send is sendto with no
/// address. A destination with addrlen 0 is no destination, except on an IP
/// datagram socket, where Linux finds it too short (EINVAL).
pub fn sys_sendto(
    fd: u64,
    buf_ptr: u64,
    len: u64,
    msg_flags: u64,
    dest_addr_ptr: u64,
    addrlen: u64,
) -> SyscallResult {
    to_result((|| {
        let (sk, status) = socket_from_fd(fd as i32)?;
        let flags = msg_flags as u32;
        let dest = match (dest_addr_ptr, addr_len(addrlen)?) {
            (0, _) => None,
            (_, 0) if matches!(sk.family, AF_INET | AF_INET6) && sk.kind == SOCK_DGRAM => {
                return Err(EINVAL)
            }
            (_, 0) => None,
            (ptr, len) => Some(read_sockaddr(ptr, len, sk.family)?),
        };
        let len = len as usize;
        let sent = send_all(
            &sk,
            len,
            flags,
            is_nonblocking(status, flags),
            dest,
            |_| Ok(SendControl::default()),
            |at, piece| {
                user(userptr::read_user_bytes(
                    piece.as_mut_ptr(),
                    buf_ptr + at as u64,
                    piece.len(),
                ))
            },
        )?;
        Ok(sent as u64)
    })())
}

/// Store a received message's source address: none (a stream) stores length 0.
fn write_from(from: Option<&SockAddr>, addr_ptr: u64, addrlen_ptr: u64) -> Result<(), i32> {
    match from {
        Some(addr) => write_sockaddr(addr, addr_ptr, addrlen_ptr),
        None => user(userptr::copy_to_user(addrlen_ptr as *mut u32, &0u32)),
    }
}

/// recvfrom(fd, buf, len, flags, src_addr, addrlen); recv is recvfrom with
/// no address.
pub fn sys_recvfrom(
    fd: u64,
    buf_ptr: u64,
    len: u64,
    msg_flags: u64,
    src_addr_ptr: u64,
    addrlen_ptr: u64,
) -> SyscallResult {
    to_result((|| {
        let (sk, status) = socket_from_fd(fd as i32)?;
        let flags = msg_flags as u32;
        let len = len as usize;
        if len > 0 && !crate::memory::layout::is_valid_user_range(buf_ptr, len.min(MAX_IO)) {
            return Err(EFAULT);
        }
        let mut msg = new_recv(len, flags, is_nonblocking(status, flags));
        let received = receive_bytes(&sk, &mut msg, &mut |at, bytes| {
            user(userptr::write_user_bytes(buf_ptr + at as u64, bytes.as_ptr(), bytes.len()))
        });
        discard_rights(core::mem::take(&mut msg.rights));
        let received = received?;
        if src_addr_ptr != 0 {
            write_from(msg.from.as_ref(), src_addr_ptr, addrlen_ptr)?;
        }
        Ok(received as u64)
    })())
}

/// The Linux ABI's struct msghdr.
#[repr(C)]
#[derive(Clone, Copy)]
struct MsgHdr {
    name: u64,
    namelen: u32,
    _pad: u32,
    iov: u64,
    iovlen: u64,
    control: u64,
    controllen: u64,
    flags: i32,
    _pad2: u32,
}

const MSGHDR_NAMELEN: u64 = 8;
const MSGHDR_CONTROLLEN: u64 = 40;
const MSGHDR_FLAGS: u64 = 48;

/// struct iovec.
#[repr(C)]
#[derive(Clone, Copy)]
struct IoVec {
    base: u64,
    len: u64,
}

/// The iovec array of a msghdr: EMSGSIZE past IOV_MAX entries, EINVAL when
/// the lengths add up past what a ssize_t holds.
fn read_iovecs(ptr: u64, count: u64) -> Result<(Vec<IoVec>, usize), i32> {
    if count > IOV_MAX {
        return Err(EMSGSIZE);
    }
    let mut iovs = with_memory(|| {
        let mut iovs = Vec::new();
        iovs.try_reserve_exact(count as usize).map(|()| iovs).map_err(|_| ENOMEM)
    })?;
    let mut total: usize = 0;
    for i in 0..count {
        let at = ptr
            .checked_add(i * core::mem::size_of::<IoVec>() as u64)
            .ok_or(EFAULT)?;
        let iov: IoVec = userptr::copy_from_user(at as *const IoVec).map_err(|e| e as i32)?;
        total = total
            .checked_add(iov.len as usize)
            .filter(|t| *t <= isize::MAX as usize)
            .ok_or(EINVAL)?;
        super::staging::push_reserved(&mut iovs, iov);
    }
    Ok((iovs, total))
}

/// Copy the bytes of the iovecs from byte `skip` on into `out`.
fn gather(iovs: &[IoVec], skip: usize, out: &mut [u8]) -> Result<(), i32> {
    let mut skip = skip;
    let mut at = 0;
    for iov in iovs {
        if at == out.len() {
            break;
        }
        let len = iov.len as usize;
        if skip >= len {
            skip -= len;
            continue;
        }
        let take = (len - skip).min(out.len() - at);
        user(userptr::read_user_bytes(
            out[at..].as_mut_ptr(),
            iov.base + skip as u64,
            take,
        ))?;
        at += take;
        skip = 0;
    }
    Ok(())
}

/// Scatter `data` over the iovecs.
fn scatter(iovs: &[IoVec], data: &[u8]) -> Result<(), i32> {
    scatter_at(iovs, 0, data)
}

fn scatter_at(iovs: &[IoVec], mut skip: usize, data: &[u8]) -> Result<(), i32> {
    let mut at = 0;
    for iov in iovs {
        if at == data.len() {
            break;
        }
        let len = iov.len as usize;
        if skip >= len {
            skip -= len;
            continue;
        }
        let take = (len - skip).min(data.len() - at);
        user(userptr::write_user_bytes(
            iov.base + skip as u64,
            data[at..].as_ptr(),
            take,
        ))?;
        at += take;
        skip = 0;
    }
    Ok(())
}

/// What a sendmsg control buffer holds for this layer.
#[derive(Default)]
struct SendControl {
    /// SCM_RIGHTS's descriptors, each a counted reference taken from the
    /// caller's table.
    rights: Vec<FileDescriptor>,
    info: Option<PktInfo>,
    control6: Control6,
}

/// Read a sendmsg control buffer: SCM_RIGHTS and SCM_CREDENTIALS on an AF_UNIX socket, IP_PKTINFO,
/// IP_TTL, and IP_TOS on an IP datagram one, and IPV6_PKTINFO, IPV6_HOPLIMIT, and IPV6_TCLASS on
/// an IPv6 one. A malformed header, or another type at the level of any of
/// them, is EINVAL; messages at other levels are ignored. SCM_CREDENTIALS's go to `cred`, in
/// place of the caller's own.
fn read_control(sk: &Socket, control: u64, controllen: u64, cred: &mut UCred) -> Result<SendControl, i32> {
    if controllen == 0 {
        return Ok(SendControl::default());
    }
    if controllen as usize > CONTROL_MAX {
        return Err(ENOBUFS);
    }
    let buffer = copy_in(control, controllen as usize)?;
    let mut fds = [0; SCM_MAX_FD];
    let mut fd_count = 0;
    let (mut info, mut control6) = (None, Control6::default());
    let datagram = match sk.family {
        AF_INET => sk.kind != SOCK_STREAM,
        family => family == AF_INET6 && matches!(sk.proto, SocketProto::Udp(_)),
    };
    let mut at = 0usize;
    while at + CMSG_HDR <= buffer.len() {
        let len = u64::from_ne_bytes(buffer[at..at + 8].try_into().map_err(|_| EINVAL)?) as usize;
        let level = i32::from_ne_bytes(buffer[at + 8..at + 12].try_into().map_err(|_| EINVAL)?);
        let kind = i32::from_ne_bytes(buffer[at + 12..at + 16].try_into().map_err(|_| EINVAL)?);
        if len < CMSG_HDR || len > buffer.len() - at {
            return Err(EINVAL);
        }
        if level == SOL_SOCKET {
            if sk.family != AF_UNIX {
                return Err(EINVAL);
            }
            if kind == SCM_CREDENTIALS && len == CMSG_HDR + UCRED_SIZE {
                let word = |index: usize| {
                    let at = at + CMSG_HDR + index * 4;
                    buffer[at..at + 4].try_into().map(u32::from_ne_bytes).map_err(|_| EINVAL)
                };
                *cred = named_ucred([word(0)?, word(1)?, word(2)?])?;
                at += cmsg_align(len);
                continue;
            }
            if kind != SCM_RIGHTS {
                return Err(EINVAL);
            }
            let count = (len - CMSG_HDR) / 4;
            if fd_count + count > SCM_MAX_FD {
                return Err(EINVAL);
            }
            for (i, fd) in fds[fd_count..fd_count + count].iter_mut().enumerate() {
                let off = at + CMSG_HDR + i * 4;
                *fd = i32::from_ne_bytes(buffer[off..off + 4].try_into().map_err(|_| EINVAL)?);
            }
            fd_count += count;
        } else if level == opts::IPPROTO_IP && datagram {
            let data = &buffer[at + CMSG_HDR..at + len];
            match kind {
                opts::IP_PKTINFO => info = Some(PktInfo::parse(data)?),
                opts::IP_TTL => control6.ttl = Some(Control6::ttl(data)?),
                opts::IP_TOS => control6.tos = Some(Control6::tos(data)?),
                _ => return Err(EINVAL),
            }
        } else if level == opts::IPPROTO_IPV6 && sk.family == AF_INET6 {
            let data = &buffer[at + CMSG_HDR..at + len];
            match kind {
                opts::IPV6_PKTINFO => control6.info = Some(PktInfo6::parse(data)?),
                opts::IPV6_HOPLIMIT => control6.hop_limit = Some(Control6::byte(data)?),
                opts::IPV6_TCLASS => control6.traffic_class = Some(Control6::byte(data)?),
                _ => return Err(EINVAL),
            }
        }
        at += cmsg_align(len);
    }
    let rights = with_memory(|| clone_send_rights(&fds[..fd_count]))?;
    Ok(SendControl { rights, info, control6 })
}

fn clone_send_rights(fds: &[i32]) -> Result<Vec<FileDescriptor>, i32> {
    if fds.is_empty() {
        return Ok(Vec::new());
    }
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let guard = crate::process::manager();
    let manager = guard.as_ref().ok_or(ESRCH)?;
    let (_, process) = manager.find_process_by_thread(tid).ok_or(ESRCH)?;
    FileDescriptor::try_counted_copies(
        fds.iter().map(|&fd| process.fd_table.get(fd).ok_or(EBADF)),
    )
}

/// sendmsg(fd, msg, flags). A msg_namelen of 0 is no destination and one
/// past sockaddr_storage is clamped to it, as Linux's copy_msghdr_from_user
/// does; a negative one is EINVAL.
pub fn sys_sendmsg(fd: u64, msg_ptr: u64, msg_flags: u64) -> SyscallResult {
    to_result(socket_from_fd(fd as i32).and_then(|open| send_message(&open, msg_ptr, msg_flags)))
}

/// A socket and its status flags, which a call finds once.
type Open = (Arc<Socket>, u32);

fn send_message((sk, status): &Open, msg_ptr: u64, msg_flags: u64) -> Result<u64, i32> {
    let status = *status;
    let flags = msg_flags as u32;
    let hdr: MsgHdr =
        userptr::copy_from_user(msg_ptr as *const MsgHdr).map_err(|e| e as i32)?;
    if (hdr.namelen as i32) < 0 {
        return Err(EINVAL);
    }
    let (iovs, total) = read_iovecs(hdr.iov, hdr.iovlen)?;
    let dest = if hdr.name != 0 && hdr.namelen != 0 {
        Some(read_sockaddr(
            hdr.name,
            hdr.namelen.min(SOCKADDR_STORAGE),
            sk.family,
        )?)
    } else {
        None
    };
    let sent = send_all(
        sk,
        total,
        flags,
        is_nonblocking(status, flags),
        dest,
        |cred| read_control(sk, hdr.control, hdr.controllen, cred),
        |at, piece| gather(&iovs, at, piece),
    )?;
    Ok(sent as u64)
}

/// Describe and install the rights that fit the control buffer and the
/// descriptor limit. The slots are already held, so this needs no memory.
fn deliver_rights(
    rights: Vec<FileDescriptor>,
    slots: Vec<i32>,
    control: u64,
    controllen: u64,
    cloexec: bool,
) -> (usize, bool, Vec<i32>) {
    if slots.is_empty() {
        let truncated = !rights.is_empty();
        discard_rights(rights);
        return (0, truncated, slots);
    }
    let fit = slots.len();
    let len = CMSG_HDR + fit * 4;
    let mut header = [0u8; CMSG_HDR];
    header[..8].copy_from_slice(&(len as u64).to_ne_bytes());
    header[8..12].copy_from_slice(&SOL_SOCKET.to_ne_bytes());
    header[12..16].copy_from_slice(&SCM_RIGHTS.to_ne_bytes());
    let written = user(userptr::write_user_bytes(control, header.as_ptr(), CMSG_HDR)).and_then(
        |()| {
            user(userptr::write_user_bytes(
                control + CMSG_HDR as u64,
                slots.as_ptr() as *const u8,
                fit * 4,
            ))
        },
    );
    if written.is_err() {
        unhold(&slots);
        discard_rights(rights);
        return (0, true, Vec::new());
    }
    let truncated = fit < rights.len();
    let mut rights = rights.into_iter();
    let installed = install(
        &slots,
        rights.by_ref().take(fit).map(|mut entry| {
            entry.flags = if cloexec { flags::FD_CLOEXEC } else { 0 };
            entry
        }),
    );
    discard_rights(rights);
    // Only the installed slots are this call's to close if a later step
    // fails: the rest were given back, and a CLONE_FILES sharer may hold
    // their numbers by then.
    let mut slots = slots;
    slots.truncate(installed);
    (cmsg_align(len).min(controllen as usize), truncated, slots)
}

/// Write `control` to the caller's buffer of `room` bytes at `at`: the bytes
/// used, and whether any were left out. As Linux does, a message that does not
/// fit is cut short, one whose header does not fit ends the list, and one that cannot be
/// written is left out: the message itself has been received, and that is no error.
fn write_control(control: &ControlList, at: u64, room: usize) -> (usize, bool) {
    let mut used = 0;
    for item in control.iter() {
        let left = room - used;
        if left < CMSG_HDR {
            return (used, true);
        }
        let len = CMSG_HDR + item.data().len();
        let given = len.min(left);
        let mut header = [0u8; CMSG_HDR];
        header[..8].copy_from_slice(&(given as u64).to_ne_bytes());
        header[8..12].copy_from_slice(&item.level.to_ne_bytes());
        header[12..].copy_from_slice(&item.kind.to_ne_bytes());
        let to = at + used as u64;
        let written = userptr::write_user_bytes(to, header.as_ptr(), CMSG_HDR)
            .and_then(|()| userptr::write_user_bytes(to + CMSG_HDR as u64, item.data().as_ptr(), given - CMSG_HDR));
        if written.is_err() {
            continue;
        }
        if given < len {
            return (room, true);
        }
        used += cmsg_align(len).min(left);
    }
    (used, false)
}

/// recvmsg(fd, msg, flags). The returned msg_flags carry MSG_CMSG_CLOEXEC
/// when it was asked for, as Linux's do.
pub fn sys_recvmsg(fd: u64, msg_ptr: u64, msg_flags: u64) -> SyscallResult {
    to_result(socket_from_fd(fd as i32).and_then(|open| receive_message(&open, msg_ptr, msg_flags)))
}

fn receive_message((sk, status): &Open, msg_ptr: u64, msg_flags: u64) -> Result<u64, i32> {
    let status = *status;
    let flags = msg_flags as u32;
    let hdr: MsgHdr =
        userptr::copy_from_user(msg_ptr as *const MsgHdr).map_err(|e| e as i32)?;
    let (iovs, total) = read_iovecs(hdr.iov, hdr.iovlen)?;
    for iov in &iovs {
        if iov.len != 0
            && !crate::memory::layout::is_valid_user_range(iov.base, iov.len as usize)
        {
            return Err(EFAULT);
        }
    }
    let mut msg = new_recv(total, flags, is_nonblocking(status, flags));
    let passes_cred = sk.family == AF_UNIX && sk.common.passes_cred();
    // SCM_CREDENTIALS goes before SCM_RIGHTS.
    let before = if passes_cred { cmsg_align(CMSG_HDR + UCRED_SIZE) } else { 0 };
    let room = if hdr.control == 0 {
        0
    } else {
        (hdr.controllen as usize).saturating_sub(before + CMSG_HDR) / core::mem::size_of::<i32>()
    };
    let unix_waitall = sk.family == AF_UNIX
        && sk.kind == SOCK_STREAM
        && flags & (MSG_PEEK | MSG_WAITALL) == MSG_WAITALL;
    let mut slots = Vec::new();
    let mut prepared = false;
    let received = if matches!(&sk.proto, SocketProto::Tcp(_)) && flags & MSG_OOB == 0 {
        receive_bytes(sk, &mut msg, &mut |at, bytes| scatter_at(&iovs, at, bytes))
    } else {
        receive(sk, &mut msg, &mut |msg| {
        if !prepared {
            // AF_UNIX commits queued bytes only after this callback.
            // A stream WAITALL may copy again when later rights arrive.
            // Hold room for those rights before the first payload copy.
            let want = if unix_waitall
                && msg.rights.is_empty()
                && !msg.data.is_empty()
                && msg.data.len() < msg.cap
            {
                room.min(SCM_MAX_FD)
            } else {
                room.min(msg.rights.len())
            };
            (slots, _) = hold_prefix(want)?;
            prepared = true;
        }
        scatter(&iovs, &msg.data)
        })
    };
    let rights = core::mem::take(&mut msg.rights);
    let received = match received {
        Ok(n) => n,
        Err(errno) => {
            unhold(&slots);
            discard_rights(rights);
            return Err(errno);
        }
    };
    let namelen_ptr = msg_ptr + MSGHDR_NAMELEN;
    let named = if hdr.name != 0 {
        write_from(msg.from.as_ref(), hdr.name, namelen_ptr)
    } else {
        user(userptr::copy_to_user(namelen_ptr as *mut u32, &0u32))
    };
    if let Err(errno) = named {
        unhold(&slots);
        discard_rights(rights);
        return Err(errno);
    }
    let used_slots = slots.len().min(rights.len());
    unhold(&slots[used_slots..]);
    slots.truncate(used_slots);
    if let Some(cred) = msg.cred.filter(|_| passes_cred) {
        msg.control.tell_words(SOL_SOCKET, SCM_CREDENTIALS, cred.shown());
    }
    let control_room = if hdr.control == 0 { 0 } else { hdr.controllen as usize };
    let (told, cut) = write_control(&msg.control, hdr.control, control_room);
    let (used, truncated, installed) = deliver_rights(
        rights,
        slots,
        hdr.control + told as u64,
        (control_room - told) as u64,
        flags & MSG_CMSG_CLOEXEC != 0,
    );
    let mut out_flags = msg.out_flags | (flags & MSG_CMSG_CLOEXEC);
    if truncated || cut {
        out_flags |= MSG_CTRUNC;
    }
    let header = user(userptr::copy_to_user(
        (msg_ptr + MSGHDR_CONTROLLEN) as *mut u64,
        &((told + used) as u64),
    ))
    .and_then(|()| {
        user(userptr::copy_to_user(
            (msg_ptr + MSGHDR_FLAGS) as *mut i32,
            &(out_flags as i32),
        ))
    });
    if let Err(errno) = header {
        // The caller cannot learn which descriptors arrived: close them.
        close_own(&installed);
        return Err(errno);
    }
    Ok(received as u64)
}

/// struct mmsghdr of sendmmsg(2): a message, and how much of it was sent or received.
const MMSGHDR_SIZE: u64 = 64;
const MMSGHDR_LEN: u64 = 56;

/// Pass up to `count` messages of the array at `at`, with the one socket that `fd`
/// stands for, to `each`, which says how
/// long one was, or None to end without it. An error after the first message
/// ends the call with the number that went through (sendmmsg(2), recvmmsg(2)).
fn each_message(
    fd: u64, at: u64, count: u64, mut each: impl FnMut(&Open, u64, u64) -> Result<Option<u64>, i32>,
) -> SyscallResult {
    const UIO_MAXIOV: u32 = 1024;
    to_result((|| {
        let open = socket_from_fd(fd as i32)?;
        for index in 0..u64::from((count as u32).min(UIO_MAXIOV)) {
            let message = at.wrapping_add(index * MMSGHDR_SIZE);
            let done = each(&open, index, message).and_then(|length| {
                let Some(length) = length else { return Ok(false) };
                user(userptr::copy_to_user(message.wrapping_add(MMSGHDR_LEN) as *mut u32, &(length as u32)))?;
                Ok(true)
            });
            match done {
                Ok(true) => {}
                Err(errno) if index == 0 => return Err(errno),
                Ok(false) | Err(_) => return Ok(index),
            }
        }
        Ok(u64::from((count as u32).min(UIO_MAXIOV)))
    })())
}

pub fn sys_sendmmsg(fd: u64, messages: u64, count: u64, flags: u64) -> SyscallResult {
    each_message(fd, messages, count, |open, _, message| send_message(open, message, flags).map(Some))
}

/// recvmmsg(2): the time limit is looked at after each message only, and what
/// is left of it is written back.
pub fn sys_recvmmsg(fd: u64, messages: u64, count: u64, flags: u64, limit: u64) -> SyscallResult {
    use crate::ipc::wait::{self, IpcDeadline};
    let end = match wait::relative(limit) {
        Ok(IpcDeadline::Monotonic(end)) => Some(end),
        Ok(_) => None,
        Err(errno) => return SyscallResult::Err(errno),
    };
    let one = flags as u32 & MSG_WAITFORONE != 0;
    let flags = flags & !u64::from(MSG_WAITFORONE);
    let left = || end.map(|end| end.saturating_sub(wait::monotonic_ns()));
    let result = each_message(fd, messages, count, |open, index, message| {
        if index > 0 && left() == Some(0) {
            return Ok(None);
        }
        let flags = if one && index > 0 { flags | u64::from(MSG_DONTWAIT) } else { flags };
        receive_message(open, message, flags).map(Some)
    });
    if let (Some(left), SyscallResult::Ok(_)) = (left(), &result) {
        let time = super::time::Timespec { tv_sec: (left / NANOSECONDS) as i64, tv_nsec: (left % NANOSECONDS) as i64 };
        if let Err(errno) = userptr::copy_to_user(limit as *mut super::time::Timespec, &time) {
            return SyscallResult::Err(errno);
        }
    }
    result
}

const NANOSECONDS: u64 = 1_000_000_000;

crate::syscall::plain_data::plain_data! {
    IoVec { base, len }
    MsgHdr { name, namelen, _pad, iov, iovlen, control, controllen, flags, _pad2 }
}
