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

pub mod harness;
pub mod net;
pub mod random;

pub mod time {
    /// The harness clock, as the kernel's monotonic clock reports it.
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        let ms = crate::harness::now_ms();
        (ms / 1_000, (ms % 1_000) * 1_000_000)
    }
}

pub mod process {
    pub use process::ProcessId;

    pub fn process_manager_held_on_current_cpu() -> bool {
        false
    }

    pub mod privilege {
        pub enum Operation {
            LowPort,
        }
        pub fn require(_: Operation) -> Result<(), i32> {
            unreachable!("the TCP fixture only uses unprivileged ports")
        }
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
    pub struct Process {
        pub thread_group_id: Option<u64>,
        pub cred: Credentials,
        pub fd_table: crate::ipc::fd::FdTableInner,
        pub id: ProcessId,
        pub lock_owner: LockOwner,
    }
    pub struct Credentials {
        pub euid: u32,
        pub egid: u32,
    }
    impl Manager {
        pub fn find_process_by_thread(&self, _: u64) -> Option<(ProcessId, &Process)> {
            Some((self.process.id, &self.process))
        }
        pub fn find_process_by_thread_mut(&mut self, _: u64) -> Option<(ProcessId, &mut Process)> {
            Some((self.process.id, &mut self.process))
        }
    }
    pub fn manager() -> Option<Manager> {
        let fd = SOCKET_FD.with(|fd| {
            fd.borrow().as_ref().map(|entry| {
                let crate::ipc::fd::FdKind::Socket(sk) = &entry.kind else {
                    unreachable!()
                };
                crate::ipc::fd::FileDescriptor {
                    kind: crate::ipc::fd::FdKind::Socket(sk.clone()),
                    flags: entry.flags,
                }
            })
        })?;
        Some(Manager {
            process: Process {
                thread_group_id: None,
                cred: Credentials { euid: 0, egid: 0 },
                fd_table: crate::ipc::fd::FdTableInner(fd),
                id: ProcessId(1),
                lock_owner: LockOwner,
            },
        })
    }

    pub mod process {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct ProcessId(pub u64);
        impl ProcessId {
            pub fn new(id: u64) -> Self {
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
        pub struct WaitQueueHead;
        impl WaitQueueHead {
            pub fn new() -> Self {
                Self
            }
            pub fn wake_up(&self) {}
        }
    }

    pub mod process_task {
        pub fn close_extracted_fd(_: crate::ipc::fd::FileDescriptor) {
            unreachable!("the TCP fixture has no stashed descriptors");
        }
    }

    pub mod softirqd {
        pub fn current_cpu() -> usize {
            0
        }

        pub fn is_initialized() -> bool {
            true
        }

        pub fn do_softirq() -> bool {
            crate::per_cpu::run_softirqs()
        }
    }

    pub mod thread {
        #[derive(PartialEq, Eq)]
        pub enum ThreadPrivilege {
            User,
        }
        pub struct Thread {
            pub privilege: ThreadPrivilege,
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
        pub fn current_thread_id() -> Option<u64> {
            Some(1)
        }
        pub fn yield_current() {}
        pub fn unblock_thread(_tid: u64) {}
        pub fn wake_thread_any_context(_tid: u64) -> WakeOutcome {
            WakeOutcome::NoTarget
        }
    }

    /// `ktcptimerd` does not start: the checks run its pass themselves.
    pub mod kthread {
        pub struct KthreadHandle;
        impl KthreadHandle {
            pub fn tid(&self) -> u64 {
                2
            }
        }
        pub fn kthread_run<F: FnOnce() + Send + 'static>(
            _func: F,
            _name: &str,
        ) -> Result<KthreadHandle, ()> {
            Ok(KthreadHandle)
        }
    }
}

pub mod ipc {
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
        pub fn close_owner(_: crate::process::ProcessId, _: Option<u64>) -> u64 {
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

pub mod socket;

/// One CPU's interrupt state, per test thread. A device interrupt raises a
/// softirq that runs at interrupt exit, or later at the end of a section
/// that disabled bottom halves.
pub mod per_cpu {
    use std::cell::{Cell, RefCell};

    std::thread_local! {
        static BH_DISABLED: Cell<u32> = const { Cell::new(0) };
        static SERVING: Cell<bool> = const { Cell::new(false) };
        static PENDING: RefCell<Vec<Box<dyn FnOnce()>>> = const { RefCell::new(Vec::new()) };
        static PREEMPTION: Cell<Option<Box<dyn FnOnce()>>> = const { Cell::new(None) };
    }

    pub fn in_interrupt() -> bool {
        SERVING.get()
    }

    pub fn bh_disable() {
        BH_DISABLED.set(BH_DISABLED.get() + 1);
    }

    pub fn bh_enable() {
        BH_DISABLED.set(BH_DISABLED.get() - 1);
        if preempt_count() == 0 {
            if let Some(switch) = PREEMPTION.take() {
                switch();
            }
        }
    }

    /// The scheduler may switch this thread out at the next point where
    /// re-enabling bottom halves makes it preemptible; `switch` observes
    /// the state the thread leaves behind there.
    pub fn at_next_preemption_point(switch: impl FnOnce() + 'static) {
        PREEMPTION.set(Some(Box::new(switch)));
    }

    pub fn preempt_count() -> u32 {
        BH_DISABLED.get() + u32::from(SERVING.get())
    }

    /// Whether the scheduler could switch this thread out here.
    pub fn preemptible() -> bool {
        preempt_count() == 0
    }

    pub fn softirq_pending() -> u32 {
        PENDING.with_borrow(|pending| u32::from(!pending.is_empty()))
    }

    /// A device interrupt on this CPU whose softirq is `softirq`.
    pub fn interrupt(softirq: impl FnOnce() + 'static) {
        PENDING.with_borrow_mut(|pending| pending.push(Box::new(softirq)));
        crate::task::softirqd::do_softirq();
    }

    pub(crate) fn run_softirqs() -> bool {
        if preempt_count() != 0 {
            return false;
        }
        let mut ran = false;
        while let Some(softirq) =
            PENDING.with_borrow_mut(|pending| (!pending.is_empty()).then(|| pending.remove(0)))
        {
            SERVING.set(true);
            softirq();
            SERVING.set(false);
            ran = true;
        }
        ran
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

std::thread_local! {
    static IRQ_MASKED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
}

pub fn arch_without_interrupts<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            IRQ_MASKED.set(self.0);
        }
    }
    let _restore = Restore(IRQ_MASKED.replace(true));
    f()
}

pub(crate) fn interrupts_masked() -> bool {
    IRQ_MASKED.get()
}

pub fn arch_interrupts_enabled() -> bool {
    !IRQ_MASKED.get()
}

pub fn arch_halt_with_interrupts() {}

mod newreno_checks;
mod offload_checks;
mod window_checks;

mod concurrency_checks;
mod lookup_checks;
mod nagle_checks;

mod fail_alloc;
mod packet_checks;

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
        src_ip: flow.id.remote_ip,
        dst_ip: flow.id.local_ip,
        payload: &segment,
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

pub mod fs {
    pub mod locks {
        pub fn release_closed(_: u64, _: &crate::ipc::fd::FdKind) {
            unreachable!()
        }
    }
}

pub mod memory {
    pub use virtio_net_host_tests::memory::dma;
    pub mod layout {
        pub fn is_valid_user_range(start: u64, len: usize) -> bool {
            start != 0 && start.checked_add(len as u64).is_some()
        }
    }
}
