//! Run the real TCP socket adapter and option dispatch against the scripted
//! peer. Other protocol adapters, FD lookup and sleeping are outside this fixture.
#![allow(dead_code)]

#[path = "../../../kernel/src/socket/addr6.rs"]
pub mod addr6;
#[path = "../../../kernel/src/socket/control.rs"]
pub mod control;
#[path = "../../../kernel/src/socket/datagram.rs"]
pub mod datagram;
#[path = "../../../kernel/src/socket/object.rs"]
pub mod object;
#[path = "../../../kernel/src/socket/opts.rs"]
pub mod opts;
#[allow(dead_code)] // Only packet sockets run filters.
#[path = "../../../kernel/src/socket/filter.rs"]
pub mod filter;
#[path = "../../../kernel/src/socket/owner.rs"]
pub mod owner;
#[path = "../../../kernel/src/socket/tcp.rs"]
pub mod tcp;

pub mod unix_msg {
    pub struct RightsSender {
        pub uid: crate::attrs::Kuid,
        pub limit: Option<u64>,
    }
}

pub mod addr {
    pub const AF_INET6: u16 = 10;
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SockAddr {
        Unspec,
        UnspecInet { addr: [u8; 4], port: u16 },
        Unix,
        Inet { addr: [u8; 4], port: u16 },
        Inet6 { addr: [u8; 16], port: u16, scope_id: u32 },
    }
    /// `from` points to a `SockAddr`, or is 0 for memory that cannot be read.
    pub fn read_sockaddr(from: u64, _: u32, _: u16) -> Result<SockAddr, i32> {
        if from == 0 {
            return Err(crate::errno::EFAULT);
        }
        Ok(unsafe { *(from as *const SockAddr) })
    }
    pub fn write_sockaddr(_: &SockAddr, _: u64, _: u64) -> Result<(), i32> {
        unreachable!()
    }
}

pub mod wait {
    use super::object::Socket;
    use crate::errno::EAGAIN;
    use core::cell::RefCell;

    thread_local! {
        static ON_WAIT: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    }

    pub fn on_wait(hook: impl FnOnce() + 'static) {
        ON_WAIT.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    thread_local! {
        static REFUSE_REGISTRATION: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }

    /// The next blocking wait fails as the kernel's does when registering
    /// the waiter on the socket's queue is refused (`socket/wait.rs`).
    pub fn refuse_next_registration() {
        REFUSE_REGISTRATION.with(|refuse| refuse.set(true));
    }

    thread_local! {
        static SIGNAL: core::cell::Cell<Option<i32>> = const { core::cell::Cell::new(None) };
    }

    /// A signal ends the next wait that has to sleep, with `error`.
    pub fn signal_next_wait(error: i32) {
        SIGNAL.with(|signal| signal.set(Some(error)));
    }

    pub fn now_ns() -> u64 {
        crate::harness::now_ms() * 1_000_000
    }

    pub fn wait_until<R>(
        _: &Socket,
        nonblock: bool,
        _: Option<u64>,
        mut check: impl FnMut() -> Option<Result<R, i32>>,
    ) -> Result<R, i32> {
        if let Some(result) = check() {
            return result;
        }
        if !nonblock {
            if REFUSE_REGISTRATION.with(|refuse| refuse.replace(false)) {
                return Err(crate::errno::ENOMEM);
            }
            let hook = ON_WAIT.with(|slot| slot.borrow_mut().take());
            if let Some(hook) = hook {
                hook();
                if let Some(result) = check() {
                    return result;
                }
            }
            if let Some(error) = SIGNAL.with(|signal| signal.take()) {
                return Err(error);
            }
        }
        Err(EAGAIN)
    }
}

// No TCP test constructs a socket from another protocol.
pub struct UnusedProtocol<const UNIX: bool>(core::convert::Infallible);

impl UnusedProtocol<true> {
    pub fn supports_kind(_: u16) -> bool {
        unreachable!()
    }
    pub fn new<T>(_: T) -> Self {
        unreachable!()
    }
    pub fn new_pair(
        _: u16,
        _: object::UCred,
    ) -> Result<
        (
            alloc::sync::Arc<object::Socket>,
            alloc::sync::Arc<object::Socket>,
        ),
        i32,
    > {
        unreachable!()
    }
}

impl<const UNIX: bool> UnusedProtocol<UNIX> {
    pub fn detach(&mut self) -> Self {
        match self.0 {}
    }
    pub fn attach(&self, _: &[u8]) -> Result<(), i32> {
        match self.0 {}
    }
}

impl<const UNIX: bool> object::ProtoOps for UnusedProtocol<UNIX> {
    fn bind(&self, _: &alloc::sync::Arc<object::Socket>, _: &addr::SockAddr) -> Result<(), i32> {
        match self.0 {}
    }
    fn connect(
        &self,
        _: &alloc::sync::Arc<object::Socket>,
        _: &addr::SockAddr,
        _: bool,
    ) -> Result<(), i32> {
        match self.0 {}
    }
    fn sendmsg(
        &self,
        _: &alloc::sync::Arc<object::Socket>,
        _: &mut object::SendMsg,
    ) -> Result<usize, i32> {
        match self.0 {}
    }
    fn recvmsg(
        &self,
        _: &alloc::sync::Arc<object::Socket>,
        _: &mut object::RecvMsg,
    ) -> Result<usize, i32> {
        match self.0 {}
    }
    fn shutdown(&self, _: &alloc::sync::Arc<object::Socket>, _: u8) -> Result<(), i32> {
        match self.0 {}
    }
    fn try_local_name(&self, _: &object::Socket) -> Result<addr::SockAddr, i32> {
        match self.0 {}
    }
    fn peer_name(&self, _: &object::Socket) -> Result<addr::SockAddr, i32> {
        match self.0 {}
    }
    fn poll(&self, _: &object::Socket) -> u16 {
        match self.0 {}
    }
    fn release(&self, _: &object::Socket) {
        match self.0 {}
    }
}

pub mod udp {
    pub type UdpSock = super::UnusedProtocol<false>;
    impl UdpSock {
        pub fn new() -> Result<Self, i32> {
            unreachable!()
        }
    }
}

pub mod unix {
    pub type UnixSock = super::UnusedProtocol<true>;
}

pub mod icmp6 {
    pub type Icmp6Sock = super::UnusedProtocol<false>;
    pub fn open() -> Result<alloc::sync::Arc<super::object::Socket>, i32> {
        unreachable!()
    }
    pub fn raw_protocol(_: i32) -> bool {
        false
    }
    pub fn open_raw(_: u16) -> Result<alloc::sync::Arc<super::object::Socket>, i32> {
        unreachable!()
    }
}
/// No TCP test asks to be told of paths.
pub mod paths6 {
    pub fn follow(_: &alloc::sync::Arc<super::object::Socket>, _: bool) -> Result<(), i32> {
        unreachable!()
    }
    pub fn forget(_: &super::object::Socket) {}
}
/// No TCP test joins a group.
pub struct NoGroups;
impl NoGroups {
    pub const fn new() -> Self {
        Self
    }
    pub fn join(&self, _: &[u8]) -> Result<(), i32> {
        unreachable!()
    }
    pub fn leave(&self, _: &[u8]) -> Result<(), i32> {
        unreachable!()
    }
    pub fn leave_all(&self) {}
    pub fn has(&self, _: crate::net::interface::Link, _: [u8; 4]) -> bool {
        false
    }
}
pub mod groups6 {
    pub const REQUEST: usize = 20;
    pub use super::NoGroups as Groups6;
}
pub mod groups4 {
    pub const REQUEST: usize = 12;
    pub use super::NoGroups as Groups4;
    pub fn interface(_: &[u8]) -> Result<Option<(crate::net::interface::Link, [u8; 4])>, i32> {
        unreachable!()
    }
}
pub mod netlink {
    pub const AF_NETLINK: u16 = 16;
    pub type NetlinkSock = super::UnusedProtocol<false>;
    pub fn has_protocol(_: i32) -> bool {
        false
    }
    pub fn open(_: u16, _: u16) -> Result<alloc::sync::Arc<super::object::Socket>, i32> {
        unreachable!()
    }
}
pub mod icmp {
    pub type IcmpSock = super::UnusedProtocol<false>;
    pub fn open(_: u16, _: u16) -> Result<alloc::sync::Arc<super::object::Socket>, i32> {
        unreachable!()
    }
}


pub mod packet {
    pub type PacketSock = super::UnusedProtocol<false>;
    pub fn open(_: u16, _: u16) -> Result<alloc::sync::Arc<super::object::Socket>, i32> {
        unreachable!()
    }
}
