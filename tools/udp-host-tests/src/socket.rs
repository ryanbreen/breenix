pub mod addr {
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum SockAddr {
        Unspec,
        UnspecInet { addr: [u8; 4], port: u16 },
        Inet { addr: [u8; 4], port: u16 },
        Inet6 { addr: [u8; 16], port: u16, scope_id: u32 },
        Netlink { port: u32, groups: u32 },
        Unix,
    }
}
pub mod object {
    use super::addr::SockAddr;
    use super::control::{Control6, ControlList, PktInfo};
    use super::groups4::Groups4;
    use super::groups6::Groups6;
    use super::icmp::IcmpSock;
    use super::icmp6::Icmp6Sock;
    use super::netlink::NetlinkSock;
    use super::opts::SockOpts;
    use super::udp::UdpSock;
    use crate::net::interface::Link;
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicI32, AtomicU64, AtomicU8, Ordering};
    pub struct Socket {
        pub family: u16,
        pub kind: u16,
        pub protocol: u16,
        pub common: SocketCommon,
        pub proto: SocketProto,
    }
    pub enum SocketProto {
        Udp(UdpSock),
        Icmp(IcmpSock),
        Icmp6(Icmp6Sock),
        Netlink(NetlinkSock),
        // Of these there are none (`super::absent`).
        #[allow(dead_code)]
        Tcp(super::absent::Tcp),
        #[allow(dead_code)]
        Unix(super::absent::Unix),
        #[allow(dead_code)]
        Packet(super::absent::Packet),
    }
    /// What a number comes from, as the kernel's sockets have one each.
    static NEXT_INO: AtomicU64 = AtomicU64::new(0x5000);
    pub fn next_ino() -> u64 {
        NEXT_INO.load(Ordering::Relaxed)
    }
    pub fn unix_sockets() -> Result<Vec<std::sync::Weak<Socket>>, i32> {
        Ok(Vec::new())
    }
    pub fn unix_sockets_before(_: usize) -> Result<(Vec<(usize, std::sync::Weak<Socket>)>, usize), i32> {
        Ok((Vec::new(), 0))
    }
    impl Socket {
        pub fn new(
            family: u16,
            kind: u16,
            protocol: u16,
            proto: SocketProto,
        ) -> Result<Arc<Self>, i32> {
            Ok(Arc::new(Self {
                family,
                kind,
                protocol,
                common: SocketCommon::new(),
                proto,
            }))
        }
        pub fn ops(&self) -> &dyn ProtoOps {
            match &self.proto {
                SocketProto::Udp(udp) => udp,
                SocketProto::Icmp(icmp) => icmp,
                SocketProto::Icmp6(icmp) => icmp,
                SocketProto::Netlink(netlink) => netlink,
                SocketProto::Tcp(sock) => match sock.0 {},
                SocketProto::Unix(sock) => match sock.0 {},
                SocketProto::Packet(sock) => match sock.0 {},
            }
        }
    }
    impl Drop for Socket {
        fn drop(&mut self) {
            match &mut self.proto {
                SocketProto::Udp(udp) => udp.detach().release(self),
                SocketProto::Icmp(icmp) => icmp.detach().release(self),
                SocketProto::Icmp6(icmp) => icmp.detach().release(self),
                SocketProto::Netlink(netlink) => netlink.detach().release(self),
                SocketProto::Tcp(sock) => match sock.0 {},
                SocketProto::Unix(sock) => match sock.0 {},
                SocketProto::Packet(sock) => match sock.0 {},
            }
            self.common.groups4.leave_all();
            self.common.groups6.leave_all();
            super::paths6::forget(self);
        }
    }
    pub struct SocketCommon {
        error: AtomicI32,
        shut: AtomicU8,
        seq: AtomicU64,
        opts: spin::Mutex<SockOpts>,
        pub uid: crate::attrs::Kuid,
        ino: u64,
        pub groups4: Groups4,
        pub groups6: Groups6,
    }
    impl SocketCommon {
        pub fn new() -> Self {
            Self {
                error: AtomicI32::new(0),
                shut: AtomicU8::new(0),
                seq: AtomicU64::new(0),
                opts: spin::Mutex::new(SockOpts::new()),
                uid: crate::attrs::Kuid::stored(crate::process::privilege::EUID.get()),
                ino: NEXT_INO.fetch_add(1, Ordering::Relaxed),
                groups4: Groups4::new(),
                groups6: Groups6::new(),
            }
        }
        pub fn ino(&self) -> u64 {
            self.ino
        }
        pub fn set_error(&self, e: i32) {
            self.error.store(e, Ordering::Release)
        }
        pub fn take_error(&self) -> i32 {
            self.error.swap(0, Ordering::AcqRel)
        }
        pub fn peek_error(&self) -> i32 {
            self.error.load(Ordering::Acquire)
        }
        pub fn set_shut(&self, how: u8) {
            self.shut.fetch_or(
                match how {
                    0 => 1,
                    1 => 2,
                    _ => 3,
                },
                Ordering::AcqRel,
            );
        }
        pub fn shut_rd(&self) -> bool {
            self.shut.load(Ordering::Acquire) & 1 != 0
        }
        pub fn shut_wr(&self) -> bool {
            self.shut.load(Ordering::Acquire) & 2 != 0
        }
        pub fn notify(&self) {
            self.seq.fetch_add(1, Ordering::AcqRel);
        }
        pub fn notify_writable(&self) {
            self.notify();
        }
        pub fn notify_readable(&self) {
            self.notify();
        }
        pub fn with_opts<R>(&self, f: impl FnOnce(&mut SockOpts) -> R) -> R {
            f(&mut self.opts.lock())
        }
        pub fn reuseaddr(&self) -> bool {
            self.with_opts(|o| o.reuseaddr)
        }
        pub fn broadcast(&self) -> bool {
            self.with_opts(|o| o.broadcast)
        }
        pub fn keepalive(&self) -> bool {
            self.with_opts(|o| o.keepalive)
        }
        pub fn nodelay(&self) -> bool {
            self.with_opts(|o| o.nodelay)
        }
        pub fn linger(&self) -> Option<u32> {
            self.with_opts(|o| o.linger)
        }
        pub fn rcvbuf(&self) -> usize {
            self.with_opts(|o| o.rcvbuf)
        }
        pub fn sndbuf(&self) -> usize {
            self.with_opts(|o| o.sndbuf)
        }
        pub fn device(&self) -> Option<Link> {
            self.with_opts(|o| o.device)
        }
        pub fn recverr(&self) -> bool {
            self.with_opts(|o| o.recverr)
        }
        pub fn port_group(&self) -> Option<crate::attrs::Kuid> {
            self.with_opts(|o| o.reuseport).then_some(self.uid)
        }
        pub fn rcv_deadline(&self) -> Option<u64> {
            None
        }
        pub fn snd_deadline(&self) -> Option<u64> {
            None
        }
    }
    impl Default for SocketCommon {
        fn default() -> Self {
            Self::new()
        }
    }
    pub trait ProtoOps: Send + Sync {
        fn notifies(&self) -> bool {
            false
        }
        fn bind(&self, sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32>;
        fn connect(&self, sk: &Arc<Socket>, addr: &SockAddr, nonblock: bool) -> Result<(), i32>;
        fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32>;
        fn recvmsg(&self, sk: &Arc<Socket>, msg: &mut RecvMsg) -> Result<usize, i32>;
        fn shutdown(&self, sk: &Arc<Socket>, how: u8) -> Result<(), i32>;
        fn local_name(&self, sk: &Socket) -> SockAddr {
            self.try_local_name(sk).unwrap()
        }
        fn try_local_name(&self, sk: &Socket) -> Result<SockAddr, i32>;
        fn peer_name(&self, sk: &Socket) -> Result<SockAddr, i32>;
        fn poll(&self, sk: &Socket) -> u16;
        fn release(&self, sk: &Socket);
        fn is_listening(&self, _: &Socket) -> bool {
            false
        }
        fn option_set(&self, _: &Socket, _: i32, _: i32) {}
        fn setsockopt(&self, _: &Socket, _: i32, _: i32, _: &[u8]) -> Result<(), i32> {
            Err(crate::errno::ENOPROTOOPT)
        }
        fn getsockopt(&self, _: &Socket, _: i32, _: i32, _: &mut OptBuf) -> Result<(), i32> {
            Err(crate::errno::ENOPROTOOPT)
        }
    }
    pub struct OptBuf {
        pub bytes: [u8; Self::MAX],
        pub len: usize,
    }
    impl OptBuf {
        pub const MAX: usize = 41;
        pub fn new() -> Self {
            Self { bytes: [0; Self::MAX], len: 0 }
        }
        pub fn put(&mut self, value: &[u8]) {
            self.bytes[..value.len()].copy_from_slice(value);
            self.len = value.len();
        }
        pub fn put_int(&mut self, value: i32) {
            self.put(&value.to_ne_bytes());
        }
    }
    pub struct SendMsg<'a> {
        pub data: &'a [u8],
        pub dest: Option<SockAddr>,
        pub flags: u32,
        pub nonblock: bool,
        pub rights: Vec<()>,
        pub cred: (),
        pub info: Option<PktInfo>,
        pub control6: Control6,
    }
    pub struct RecvMsg {
        pub cap: usize,
        pub data: Vec<u8>,
        pub flags: u32,
        pub nonblock: bool,
        pub out_flags: u32,
        pub from: Option<SockAddr>,
        pub rights: Vec<()>,
        pub control: ControlList,
    }
}
/// The sockets of other protocols, which other crates check.
pub mod absent {
    use super::object::Socket;
    use crate::net::diag::{PacketRow, UnixRow};
    use core::convert::Infallible;
    pub struct Tcp(pub Infallible);
    pub struct Unix(pub Infallible);
    pub struct Packet(pub Infallible);
    impl Tcp {
        pub fn has_chosen_port(&self) -> bool {
            match self.0 {}
        }
        pub fn abort_listening(&self, _: &Socket) {
            match self.0 {}
        }
    }
    impl Unix {
        pub fn row(&self, _: &Socket, _waiting: bool) -> Result<UnixRow, i32> {
            match self.0 {}
        }
    }
    impl Packet {
        pub fn row(&self, _: &Socket) -> Result<PacketRow, i32> {
            match self.0 {}
        }
    }
}
pub mod packet {
    pub fn sockets() -> Result<Vec<std::sync::Weak<super::object::Socket>>, i32> {
        Ok(Vec::new())
    }
}
pub mod wait {
    /// A blocking wait first registers the caller on the socket's wait queue,
    /// which needs memory: the kernel's wait returns ENOMEM when that
    /// registration is refused (`socket/wait.rs`). The host cannot block, so a
    /// registration that succeeds ends the check.
    pub fn wait_until<R>(
        _: &super::object::Socket,
        nonblock: bool,
        deadline: Option<u64>,
        mut check: impl FnMut() -> Option<Result<R, i32>>,
    ) -> Result<R, i32> {
        assert!(deadline.is_none(), "host harness cannot certify timed waits");
        if let Some(result) = check() {
            return result;
        }
        if nonblock {
            return Err(crate::errno::EAGAIN);
        }
        let mut waiters: Vec<u64> = Vec::new();
        if waiters.try_reserve(1).is_err() {
            return Err(crate::errno::ENOMEM);
        }
        panic!("host harness cannot certify blocking waits")
    }
}
#[path = "../../../kernel/src/socket/addr6.rs"]
pub mod addr6;
#[path = "../../../kernel/src/socket/control.rs"]
pub mod control;
#[path = "../../../kernel/src/socket/datagram.rs"]
pub mod datagram;
#[path = "../../../kernel/src/socket/groups4.rs"]
pub mod groups4;
#[path = "../../../kernel/src/socket/groups6.rs"]
pub mod groups6;
#[path = "../../../kernel/src/socket/icmp.rs"]
pub mod icmp;
#[path = "../../../kernel/src/socket/icmp6.rs"]
pub mod icmp6;
#[path = "../../../kernel/src/socket/netlink.rs"]
pub mod netlink;
#[path = "../../../kernel/src/socket/opts.rs"]
pub mod opts;
#[path = "../../../kernel/src/socket/paths6.rs"]
pub mod paths6;
#[path = "../../../kernel/src/socket/ping_groups.rs"]
mod ping_groups;
#[path = "../../../kernel/src/socket/udp.rs"]
pub mod udp;
#[cfg(test)]
mod ident_checks;
