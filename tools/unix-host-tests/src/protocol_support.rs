//! Scheduler and shared-object boundaries for the production Unix protocol.
pub mod object {
    use crate::fs::attrs::{Kgid, Kuid};
    use crate::{addr::SockAddr, ipc::fd::FileDescriptor, proto::UnixSock, unix_msg::RightsSender};
    use std::sync::{
        atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering},
        Arc, Condvar, Mutex,
    };
    /// Who sends, by the kernel's IDs. The namespaces of the caller are the first ones.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct UCred {
        pub pid: ProcessId,
        pub user: Option<(Kuid, Kgid)>,
    }
    impl UCred {
        pub const NONE: Self = Self { pid: ProcessId(0), user: None };
        pub fn shown(&self) -> [u32; 3] {
            let (uid, gid) = self.user.map_or((u32::MAX, u32::MAX), |(uid, gid)| (uid.number(), gid.number()));
            [self.pid.0, uid, gid]
        }
    }
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct ProcessId(pub u32);
    std::thread_local! { static EFFECTIVE_UID: std::cell::Cell<u32> = const { std::cell::Cell::new(2) }; }
    pub fn set_effective_uid(uid: u32) { EFFECTIVE_UID.with(|current|current.set(uid)); }
    pub fn caller_ucred() -> UCred {
        UCred {
            pid: ProcessId(1),
            user: Some((Kuid::stored(EFFECTIVE_UID.with(|current|current.get())), Kgid::stored(3))),
        }
    }
    /// What the threads of a process share: the real user that they send rights as,
    /// and their RLIMIT_NOFILE.
    pub type RightsProcess = Arc<Mutex<RightsSender>>;
    const ORDINARY: RightsSender = RightsSender { uid: Kuid::stored(2), limit: Some(1024) };
    std::thread_local! {
        /// A thread that has set nothing and joined nothing is an ordinary sender, for
        /// which nothing is allocated.
        static RIGHTS_PROCESS: std::cell::RefCell<Option<RightsProcess>> =
            const { std::cell::RefCell::new(None) };
    }
    pub fn rights_process() -> RightsProcess {
        RIGHTS_PROCESS.with_borrow_mut(|process| {
            process.get_or_insert_with(|| Arc::new(Mutex::new(ORDINARY))).clone()
        })
    }
    pub fn join_rights_process(process: RightsProcess) {
        RIGHTS_PROCESS.set(Some(process));
    }
    pub fn set_rights_sender(uid: u32, limit: Option<u64>) {
        *rights_process().lock().unwrap() = RightsSender { uid: Kuid::stored(uid), limit };
    }
    pub fn rights_sender() -> Result<RightsSender, i32> {
        Ok(RIGHTS_PROCESS.with_borrow(|process| {
            process.as_ref().map_or(ORDINARY, |process| *process.lock().unwrap())
        }))
    }
    pub struct Socket {
        pub family: u16,
        pub kind: u16,
        pub protocol: u16,
        pub common: SocketCommon,
        pub proto: SocketProto,
    }
    pub enum SocketProto {
        Unix(UnixSock),
        Other,
    }
    impl SocketProto {
        pub fn detach(&mut self) -> Self {
            match self {
                Self::Unix(unix) => Self::Unix(unix.detach()),
                Self::Other => Self::Other,
            }
        }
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
                proto,
                common: SocketCommon::new(),
            }))
        }
        pub fn ops(&self) -> &dyn ProtoOps {
            match &self.proto {
                SocketProto::Unix(s) => s,
                _ => unreachable!(),
            }
        }
    }
    std::thread_local! {
        /// Where a socket's last reference leaves its release for later, as the
        /// kernel's does under the process manager; None releases at once.
        pub static LATER: std::cell::RefCell<Option<Vec<Socket>>> = const { std::cell::RefCell::new(None) };
    }
    impl Drop for Socket {
        fn drop(&mut self) {
            let later = LATER.with_borrow_mut(|later| match later {
                Some(later) => {
                    later.push(Socket {
                        family: self.family,
                        kind: self.kind,
                        protocol: self.protocol,
                        common: std::mem::replace(&mut self.common, SocketCommon::new()),
                        proto: self.proto.detach(),
                    });
                    true
                }
                None => false,
            });
            if !later {
                self.ops().release(self)
            }
        }
    }
    pub struct SocketCommon {
        shut: AtomicU8,
        pub seq: AtomicU64,
        pub waiting: AtomicBool,
        /// How many exclusive waits sleep: `notify` wakes one of them.
        pub exclusive: AtomicUsize,
        pub sndbuf: AtomicUsize,
        pub gate: Mutex<()>,
        pub changed: Condvar,
    }
    impl SocketCommon {
        pub fn new() -> Self {
            Self {
                shut: AtomicU8::new(0),
                seq: AtomicU64::new(0),
                waiting: AtomicBool::new(false),
                exclusive: AtomicUsize::new(0),
                sndbuf: AtomicUsize::new(65536),
                gate: Mutex::new(()),
                changed: Condvar::new(),
            }
        }
        /// A number of its own, as the kernel gives one.
        pub fn ino(&self) -> u64 {
            self as *const Self as u64 >> 3 & 0xffff_ffff
        }
        pub fn shut_rd(&self) -> bool {
            self.shut.load(Ordering::Acquire) & 1 != 0
        }
        pub fn shut_wr(&self) -> bool {
            self.shut.load(Ordering::Acquire) & 2 != 0
        }
        pub fn root_only(&self) -> bool { self.shut.load(Ordering::Acquire) & 4 != 0 }
        pub fn set_root_only(&self, on: bool) {
            if on { self.shut.fetch_or(4, Ordering::AcqRel); }
            else { self.shut.fetch_and(!4, Ordering::AcqRel); }
        }
        pub fn passes_cred(&self) -> bool { self.shut.load(Ordering::Acquire) & 16 != 0 }
        pub fn set_passes_cred(&self, on: bool) {
            if on { self.shut.fetch_or(16, Ordering::AcqRel); }
            else { self.shut.fetch_and(!16, Ordering::AcqRel); }
        }
        pub fn set_shut(&self, how: u8) {
            self.shut.fetch_or(
                match how {
                    0 => 1,
                    1 => 2,
                    _ => 3,
                },
                Ordering::Release,
            );
        }
        pub fn notify(&self) {
            let _guard = self.gate.lock().unwrap();
            self.seq.fetch_add(1, Ordering::Release);
            let _ = self.exclusive.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
            self.changed.notify_all();
        }
        pub fn notify_every_wait(&self) {
            self.notify();
            self.exclusive.store(0, Ordering::Release);
        }
        pub fn edges(&self) -> (u64, u64) {
            let seq = self.seq.load(Ordering::Acquire);
            (seq, seq)
        }
        pub fn snd_deadline(&self) -> Option<u64> {
            None
        }
        pub fn rcv_deadline(&self) -> Option<u64> {
            None
        }
        pub fn sndbuf(&self) -> usize {
            self.sndbuf.load(Ordering::Acquire)
        }
    }
    pub struct SendMsg<'a> {
        pub data: &'a [u8],
        pub dest: Option<SockAddr>,
        pub flags: u32,
        pub nonblock: bool,
        pub rights: Vec<FileDescriptor>,
        pub cred: UCred,
    }
    pub struct RecvMsg {
        pub cap: usize,
        pub data: Vec<u8>,
        pub flags: u32,
        pub nonblock: bool,
        pub out_flags: u32,
        pub from: Option<SockAddr>,
        pub rights: Vec<FileDescriptor>,
        pub cred: Option<UCred>,
    }
    pub struct OptBuf {
        pub bytes: [u8; 16],
        pub len: usize,
    }
    impl OptBuf {
        pub fn put_int(&mut self, value: i32) {
            self.bytes[..4].copy_from_slice(&value.to_ne_bytes()); self.len=4;
        }
    }
    pub trait ProtoOps: Send + Sync {
        fn bind(&self, sk: &Arc<Socket>, addr: &SockAddr) -> Result<(), i32>;
        fn listen(&self, sk: &Arc<Socket>, backlog: i32) -> Result<(), i32>;
        fn connect(&self, sk: &Arc<Socket>, addr: &SockAddr, nonblock: bool) -> Result<(), i32>;
        fn accept(&self, sk: &Arc<Socket>, nonblock: bool) -> Result<(Arc<Socket>, SockAddr), i32>;
        fn sendmsg(&self, sk: &Arc<Socket>, msg: &mut SendMsg) -> Result<usize, i32>;
        fn recvmsg(&self, sk: &Arc<Socket>, msg: &mut RecvMsg) -> Result<usize, i32>;
        fn recvmsg_with(
            &self,
            sk: &Arc<Socket>,
            msg: &mut RecvMsg,
            deliver: &mut dyn FnMut(&mut RecvMsg) -> Result<(), i32>,
        ) -> Result<usize, i32>;
        fn shutdown(&self, sk: &Arc<Socket>, how: u8) -> Result<(), i32>;
        fn local_name(&self, sk: &Socket) -> SockAddr {
            self.try_local_name(sk).unwrap()
        }
        fn try_local_name(&self, sk: &Socket) -> Result<SockAddr, i32>;
        fn peer_name(&self, sk: &Socket) -> Result<SockAddr, i32>;
        fn poll(&self, sk: &Socket) -> u16;
        fn edges(&self, sk: &Socket) -> (u64, u64) {
            sk.common.edges()
        }
        fn notifies(&self) -> bool {
            false
        }
        fn expect_changes(&self, _sk: &Arc<Socket>) -> Result<(), i32> {
            Ok(())
        }
        fn is_listening(&self, sk: &Socket) -> bool;
        fn at_mark(&self, sk: &Socket) -> Result<bool, i32>;
        fn getsockopt(
            &self,
            sk: &Socket,
            level: i32,
            name: i32,
            out: &mut OptBuf,
        ) -> Result<(), i32>;
        fn setsockopt(&self, _sk: &Socket, _level: i32, _name: i32, _val: &[u8]) -> Result<(), i32> {
            Err(92)
        }
        fn release(&self, sk: &Socket);
    }
}
pub mod wait {
    use std::sync::atomic::Ordering;
    pub fn wait_until<R>(
        sk: &crate::object::Socket,
        nonblock: bool,
        _deadline: Option<u64>,
        mut check: impl FnMut() -> Option<Result<R, i32>>,
    ) -> Result<R, i32> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let seq = sk.common.seq.load(Ordering::Acquire);
            if let Some(result) = check() {
                sk.common.waiting.store(false, Ordering::Release);
                return result;
            }
            if nonblock {
                return Err(11);
            }
            sk.common.waiting.store(true, Ordering::Release);
            let mut guard = sk.common.gate.lock().unwrap();
            while sk.common.seq.load(Ordering::Acquire) == seq {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                let (next, timed) = sk.common.changed.wait_timeout(guard, remaining).unwrap();
                guard = next;
                if timed.timed_out() {
                    sk.common.waiting.store(false, Ordering::Release);
                    return Err(11);
                }
            }
        }
    }
}

pub fn make_socket(kind: u16) -> std::sync::Arc<object::Socket> {
    object::Socket::new(
        1,
        kind,
        0,
        object::SocketProto::Unix(crate::proto::UnixSock::new(kind)),
    )
    .unwrap()
}
