//! Host checks of the kernel's TCP sender. `net::tcp` is kernel/src/net/tcp.rs
//! with its `tcp/` submodules, compiled unchanged; the modules beside it here
//! stand in for the kernel services it calls. Segments enter through
//! `handle_tcp`, as the receive path delivers them, and leave through
//! `send_ipv4_from`, which `harness` records instead of transmitting. The clock
//! is `harness`'s fixed clock, and the timer worker's pass is the kernel's own
//! `run_timers`.
//!
//! Device output, the scheduler and the timer thread's sleep are outside these
//! checks; they settle the protocol's decisions, not its timing on a guest.
#![cfg(test)]
#![feature(allocator_api)]
extern crate alloc;

#[path = "../../../kernel/src/syscall/errno.rs"]
pub mod errno;
pub mod syscall;
pub mod signal {
    pub mod constants {
        pub const SIGURG: u32 = 23;
        pub const SIGIO: u32 = 29;
    }
}

pub mod harness;
#[path = "../../test-support/masked.rs"]
mod masked;
pub mod irq_safe_mutex {
    pub use crate::masked::IrqSpinLock as IrqSafeMutex;
}
pub mod net;
pub mod random;

pub mod time {
    /// The harness clock, as the kernel's monotonic clock reports it.
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        let ms = crate::harness::now_ms();
        (ms / 1_000, (ms % 1_000) * 1_000_000)
    }

    pub fn get_real_time_ns() -> (i64, i64) {
        (0, 0)
    }
}

#[path = "../../../kernel/src/process/capability.rs"]
pub mod capability;
#[path = "../../test-support/namespaces.rs"]
pub mod namespaces;
pub mod process {
    pub use crate::capability;
    pub use crate::namespaces::{namespace, pid_ns, user_ns};
    pub use process::ProcessId;
    pub const RESERVED_INIT_PID: u64 = 1;
    /// The caller is in the first namespaces.
    pub mod namespaces {
        pub fn user_ns() -> super::user_ns::UserNs {
            super::user_ns::UserNs::FIRST
        }
    }

    thread_local! {
        /// Whether this thread holds PROCESS_MANAGER, as a check sets it.
        pub static PROCESS_MANAGER_HELD: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    }
    pub fn process_manager_held_on_current_cpu() -> bool {
        PROCESS_MANAGER_HELD.get()
    }

    pub mod privilege {
        pub enum Operation {
            LowPort,
            BindToDevice,
            NetAdmin,
            RawSocket,
        }
        pub fn require(operation: Operation) -> Result<(), i32> {
            match operation {
                Operation::LowPort => unreachable!("the TCP fixture only uses unprivileged ports"),
                _ if super::PRIVILEGED.get() => Ok(()),
                _ => Err(crate::errno::EPERM),
            }
        }
    }

    thread_local! {
        /// The caller's identity, as a check sets it.
        pub static EUID: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
        pub static PRIVILEGED: core::cell::Cell<bool> = const { core::cell::Cell::new(true) };
    }

    pub struct Manager {
        process: Process,
    }
    pub struct LockOwner;
    impl LockOwner {
        pub fn id(&self) -> u64 {
            0
        }
    }
    thread_local! {
        static SOCKET_FD: core::cell::RefCell<Option<crate::ipc::fd::FileDescriptor>> =
            const { core::cell::RefCell::new(None) };
    }
    pub fn with_socket_fd<T>(
        socket: alloc::sync::Arc<crate::socket::object::Socket>,
        f: impl FnOnce() -> T,
    ) -> T {
        SOCKET_FD.with(|fd| {
            fd.replace(Some(crate::ipc::fd::FileDescriptor {
                kind: crate::ipc::fd::FdKind::Socket(socket),
                flags: 0,
            }))
        });
        let _clear = scopeguard();
        f()
    }
    fn scopeguard() -> impl Drop {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                SOCKET_FD.with(|fd| fd.replace(None));
            }
        }
        Clear
    }
    use crate::attrs::{Kgid, Kuid};
    pub struct Process {
        pub thread_group_id: Option<ProcessId>,
        pub cred: Credentials,
        pub fd_table: crate::ipc::fd::FdTableInner,
        pub id: ProcessId,
        pub pid_ns: pid_ns::PidNs,
        pub lock_owner: LockOwner,
        pub limits: limits::Limits,
    }
    pub struct Credentials {
        pub uid: Kuid,
        pub euid: Kuid,
        pub suid: Kuid,
        pub gid: Kgid,
        pub egid: Kgid,
        pub sgid: Kgid,
        pub user_ns: user_ns::UserNs,
    }
    impl Process {
        pub fn thread_group(&self) -> ProcessId {
            self.thread_group_id.unwrap_or(self.id)
        }
        pub fn named(&self) -> pid_ns::Named {
            pid_ns::Named::new(self.thread_group(), None)
        }
    }
    impl Credentials {
        pub fn past_user_limits(&self) -> bool {
            true
        }
        pub fn has(&self, _: u32, _: user_ns::Over<'_>) -> bool {
            unreachable!("TCP sends no credentials")
        }
    }
    /// Only a sender of rights asks for a limit, and no TCP socket is one.
    pub mod limits {
        pub const NOFILE: usize = 7;
        pub struct Limits;
        pub struct Limit {
            pub soft: u64,
        }
        impl Limits {
            pub fn get(&self, _: usize) -> Limit {
                unreachable!("TCP sends no rights")
            }
        }
    }
    impl Manager {
        pub fn find_process_by_thread(&self, _: u64) -> Option<(ProcessId, &Process)> {
            Some((self.process.id, &self.process))
        }
        pub fn find_process_by_thread_mut(&mut self, _: u64) -> Option<(ProcessId, &mut Process)> {
            Some((self.process.id, &mut self.process))
        }
        pub fn get_process(&self, id: ProcessId) -> Option<&Process> {
            (id == self.process.id).then_some(&self.process)
        }
    }
    pub fn manager() -> Option<Manager> {
        let held = SOCKET_FD.with(|fd| {
            fd.borrow().as_ref().map(|entry| {
                let crate::ipc::fd::FdKind::Socket(sk) = &entry.kind else {
                    unreachable!()
                };
                crate::ipc::fd::FileDescriptor {
                    kind: crate::ipc::fd::FdKind::Socket(sk.clone()),
                    flags: entry.flags,
                }
            })
        });
        let other = crate::ipc::fd::FileDescriptor { kind: crate::ipc::fd::FdKind::Other, flags: 0 };
        let fd = held.or_else(|| (EUID.get() != 0).then_some(other))?;
        Some(Manager {
            process: Process {
                thread_group_id: None,
                cred: {
                    let user = Kuid::stored(EUID.get());
                    let group = Kgid::ROOT;
                    let user_ns = user_ns::UserNs::FIRST;
                    Credentials { uid: user, euid: user, suid: user, gid: group, egid: group, sgid: group, user_ns }
                },
                fd_table: crate::ipc::fd::FdTableInner(fd),
                id: ProcessId(1),
                pid_ns: pid_ns::PidNs::FIRST,
                lock_owner: LockOwner,
                limits: limits::Limits,
            },
        })
    }

    pub mod process {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub struct ProcessId(pub u64);
        impl ProcessId {
            pub const fn new(id: u64) -> Self {
                Self(id)
            }
            pub fn as_u64(self) -> u64 {
                self.0
            }
        }
    }
}

/// No scheduler runs here: a block returns at once, and wakes find no thread.
pub mod task {
    pub mod waitqueue {
        pub struct WaitQueue;
        impl WaitQueue {
            pub fn new() -> Self {
                Self
            }
            pub fn notify_all(&self) {}
            pub fn notify_one(&self) {}
            pub fn has_waiters(&self) -> bool {
                false
            }
        }
    }

    pub mod process_task {
        pub fn close_extracted_fd(_: crate::ipc::fd::FileDescriptor) {
            unreachable!("the TCP fixture has no stashed descriptors");
        }
        pub fn release_deferred() {
            RELEASES_DEFERRED.set(RELEASES_DEFERRED.get() + 1);
        }
        thread_local! {
            /// How often this thread told the reclaim daemon of a release left to it.
            pub static RELEASES_DEFERRED: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
        }
    }

    pub mod deferred_work {
        pub fn current_cpu() -> usize {
            0
        }
    }

    pub mod thread {
        pub fn current_pid_ns() -> crate::process::pid_ns::PidNs {
            crate::process::pid_ns::PidNs::FIRST
        }
        #[derive(PartialEq, Eq)]
        pub enum ThreadPrivilege {
            User,
        }
        pub struct Thread {
            pub privilege: ThreadPrivilege,
        }
        thread_local! {
            /// `ThreadSignals::place`, as a check sets it.
            pub static PLACE: core::cell::Cell<(u32, u32)> = const { core::cell::Cell::new((0, 0)) };
        }
        pub struct Signals;
        impl Signals {
            pub fn place(&self) -> (u32, u32) {
                PLACE.get()
            }
            pub fn end_call(&self) {
                let (handlers, ended) = PLACE.get();
                PLACE.set((handlers, ended + 1));
            }
        }
        pub fn current_thread_signals() -> Option<&'static Signals> {
            Some(&Signals)
        }
    }
    pub mod scheduler {
        #[derive(Debug, PartialEq, Eq)]
        pub enum WakeOutcome {
            Applied,
            NoTarget,
        }
        pub struct Current;
        impl Current {
            pub fn current_thread_mut(&mut self) -> Option<&mut super::thread::Thread> {
                None
            }
            pub fn block_current_for_timer(&mut self, _deadline_ns: u64) {}
            pub fn block_current(&mut self) {}
            pub fn block_current_for_io(&mut self) {}
        }
        pub fn with_current<R>(f: impl FnOnce(&mut Current) -> R) -> Option<R> {
            Some(f(&mut Current))
        }
        thread_local! {
            /// The calling thread, as a check sets it.
            pub static CURRENT: core::cell::Cell<u64> = const { core::cell::Cell::new(1) };
        }
        pub fn current_thread_id() -> Option<u64> {
            Some(CURRENT.get())
        }
        pub fn yield_current() {}
        pub fn unblock_thread(_tid: u64) {}
        pub fn wake_thread_any_context(_tid: u64) -> WakeOutcome {
            WakeOutcome::NoTarget
        }
    }

    pub use crate::first_use;

    /// `ktcptimerd` does not start: the checks run its pass themselves.
    pub mod kthread {
        pub struct KthreadHandle;
        impl KthreadHandle {
            pub fn tid(&self) -> u64 {
                2
            }
        }
        pub fn service<F: FnOnce() + Send + 'static>(
            _func: F,
            _name: &str,
        ) -> Result<KthreadHandle, ()> {
            Ok(KthreadHandle)
        }
    }
}

pub mod ipc {
    /// The time limit of recvmmsg, which no check calls.
    pub mod wait {
        #[allow(dead_code)]
        pub enum IpcDeadline {
            Never,
            Monotonic(u64),
        }
        pub fn relative(_: u64) -> Result<IpcDeadline, u64> {
            unreachable!()
        }
        pub fn monotonic_ns() -> u64 {
            unreachable!()
        }
    }
    pub mod fd {
        use crate::socket::object::Socket;
        use alloc::sync::Arc;

        #[allow(dead_code)]
        pub enum FdKind {
            Socket(Arc<Socket>),
            Other,
            Ipc(UnusedIpc),
        }
        pub struct UnusedIpc;
        impl UnusedIpc {
            pub fn on_close(&self, _: u64) {
                unreachable!()
            }
        }
        pub mod flags {
            pub const FD_CLOEXEC: u32 = 1;
        }
        pub mod status_flags {
            pub const O_RDWR: u32 = 2;
            pub const O_NONBLOCK: u32 = 0o4000;
        }
        pub struct FdTableInner(pub FileDescriptor);
        impl FdTableInner {
            pub fn get_io(&self, fd: i32) -> Option<&FileDescriptor> {
                // Fixture descriptors have no O_PATH flag.
                self.get(fd)
            }
            pub fn get(&self, fd: i32) -> Option<&FileDescriptor> {
                (fd == 3).then_some(&self.0)
            }
            pub fn try_reserve_slot(&mut self) -> Result<i32, i32> {
                unreachable!()
            }
            pub fn release_reserved(&mut self, _: i32) {
                unreachable!()
            }
            pub fn install_held(
                &mut self,
                _: i32,
                _: FileDescriptor,
            ) -> Result<(), FileDescriptor> {
                unreachable!()
            }
            pub fn close(&mut self, _: i32) -> Result<FileDescriptor, i32> {
                unreachable!()
            }
        }
        pub struct FileDescriptor {
            pub kind: FdKind,
            pub flags: u32,
        }
        pub struct Prepared;
        impl Prepared {
            pub fn finish(self, _: FdKind) -> FileDescriptor {
                unreachable!()
            }
        }
        impl FileDescriptor {
            pub fn status_flags(&self) -> u32 {
                0
            }
            pub fn try_with_flags(_: FdKind, _: u32, _: u32) -> Result<Self, i32> {
                unreachable!()
            }
            pub fn prepare_open(_: u32) -> Result<Prepared, u64> {
                unreachable!()
            }
            pub fn try_counted_copies<'a>(
                _: impl Iterator<Item = Result<&'a Self, i32>>,
            ) -> Result<Vec<Self>, i32> {
                unreachable!()
            }
        }
    }
    pub mod object {
        pub fn close_owner(_: crate::process::ProcessId, _: Option<crate::process::ProcessId>) -> u64 {
            unreachable!()
        }
    }
    pub mod poll {
        pub mod events {
            pub const POLLIN: i16 = 0x0001;
            pub const POLLPRI: i16 = 0x0002;
            pub const POLLOUT: i16 = 0x0004;
            pub const POLLERR: i16 = 0x0008;
            pub const POLLHUP: i16 = 0x0010;
            pub const POLLRDHUP: i16 = 0x2000;
        }
    }
}

// Host fixture threads have no kernel preemption depth.
pub mod sync {
    pub use spin::Mutex as SpinLock;
    pub use spin::Mutex as SleepLock;
}

#[path = "../../../kernel/src/task/first_use.rs"]
pub mod first_use;

pub mod socket;

pub mod per_cpu {
    pub fn in_irq_context() -> bool {
        false
    }
}

pub mod tracing {
    pub const MAX_CPUS: usize = 1;
    pub mod providers {
        pub mod teardown {
            pub fn scheduler_scope_active() -> bool {
                false
            }
        }
    }
}

pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    f()
}

pub fn arch_halt_while_blocked() {}

mod ack_checks;
mod info_checks;
#[cfg(test)]
mod signature_checks;
mod tcp6_checks;
mod newreno_checks;
mod offload_checks;
mod web_checks;
mod window_checks;

mod lookup_checks;
mod line_checks;
mod two_ends_checks;
mod closing_checks;
mod crowd_checks;
mod mss_checks;
mod nagle_checks;
mod option_checks;
mod stream_release_checks;
mod urgent_checks;

mod fail_alloc;
mod packet_checks;
mod rx_batch_checks;

#[test]
fn e1_16_send_allocation_failure_precedes_queue_admission() {
    use net::tcp::{self, tcp_sendmsg};
    let _serial = harness::lock(1_000);
    let flow = harness::Flow::open(55460, 1460, false);
    let before = flow.info();
    let (result, failed) = fail_alloc::fail_nth(0, || tcp_sendmsg(&flow.id, b"first", false));
    assert!(failed);
    assert_eq!(result, Err(errno::ENOBUFS));
    assert_eq!(flow.info(), before);
    assert!(flow.sent().is_empty());
    assert_eq!(tcp_sendmsg(&flow.id, b"retry", false), Ok(5));
    assert_eq!(harness::data(&flow.sent()), [(before.send_next, 5)]);
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
}

#[test]
fn e1_16_receive_allocation_failure_drops_payload_and_fin_together() {
    use net::tcp::{self, TcpFlags, TcpState};
    const COUNTER: &str = "rx_admission_drops";

    let _serial = harness::lock(1_000);
    let flow = harness::Flow::open(55461, 1460, false);
    let mut flags = TcpFlags::ack();
    flags.fin = true;
    let segment = tcp::build_tcp_packet_with_checksum(
        flow.id.remote_ip,
        flow.id.local_ip,
        flow.id.remote_port,
        flow.id.local_port,
        flow.peer_next(),
        flow.info().send_unack,
        flags,
        65_535,
        b"data before EOF",
    );
    let ip = net::ipv4::Ipv4Packet {
        src_ip: flow.id.remote_ip.v4_part(),
        dst_ip: flow.id.local_ip.v4_part(),
        link: crate::net::interface::Link::Ethernet(0),
        payload: &segment,
        ttl: 64,
        tos: 0,
    };
    let before = harness::stat(COUNTER);
    let (_, failed) = fail_alloc::fail_nth(0, || tcp::handle_tcp(&ip, segment.as_slice()));
    assert!(failed);
    assert_eq!(harness::stat(COUNTER) - before, 1);
    assert!(!tcp::tcp_has_data(&flow.id));
    assert_eq!(tcp::tcp_get_state(&flow.id), Some(TcpState::Established));

    tcp::handle_tcp(&ip, segment.as_slice());
    assert_eq!(flow.read(32), 15);
    assert_eq!(tcp::tcp_get_state(&flow.id), Some(TcpState::CloseWait));
    tcp::tcp_close_connection(&flow.id, true, false).unwrap();
}

#[path = "../../../kernel/src/fs/attrs.rs"]
pub mod attrs;
pub mod fs {
    pub use crate::attrs;
    pub mod locks {
        pub fn release_closed(_: u64, _: &crate::ipc::fd::FdKind) {
            unreachable!()
        }
    }
}

#[path = "../../test-support/oom_once.rs"]
pub mod oom_once;
pub mod memory {
    pub use virtio_net_host_tests::memory::dma;
    pub use crate::oom_once as oom;
    pub mod layout {
        pub fn is_valid_user_range(start: u64, len: usize) -> bool {
            start != 0 && start.checked_add(len as u64).is_some()
        }
    }
}
