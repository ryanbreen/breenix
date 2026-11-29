//! Run the real TCP socket adapter and option dispatch against the scripted
//! peer. Other protocol adapters, FD lookup and sleeping are outside this fixture.
#![allow(dead_code)]

#[path = "../../../kernel/src/socket/object.rs"]
pub mod object;
#[path = "../../../kernel/src/socket/opts.rs"]
pub mod opts;
#[path = "../../../kernel/src/socket/tcp.rs"]
pub mod tcp;

pub mod addr {
    #[derive(Clone, Copy)]
    pub enum SockAddr {
        Unspec,
        Unix,
        Inet { addr: [u8; 4], port: u16 },
    }
}

pub mod wait {
    use super::object::Socket;
    use crate::errno::EAGAIN;

    pub fn now_ns() -> u64 {
        crate::harness::now_ms() * 1_000_000
    }

    pub fn wait_until<R>(
        _: &Socket,
        _: bool,
        _: Option<u64>,
        mut check: impl FnMut() -> Option<Result<R, i32>>,
    ) -> Result<R, i32> {
        check().unwrap_or(Err(EAGAIN))
    }
}

// No TCP test constructs a socket from another protocol.
pub struct UnusedProtocol(core::convert::Infallible);

impl UnusedProtocol {
    pub fn detach(&mut self) -> Self {
        match self.0 {}
    }
}

impl object::ProtoOps for UnusedProtocol {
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
    pub use super::UnusedProtocol as UdpSock;
}

pub mod unix {
    pub use super::UnusedProtocol as UnixSock;
}
