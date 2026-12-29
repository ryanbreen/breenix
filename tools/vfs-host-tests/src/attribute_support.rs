//! Scheduler and process lookup shims for the production credential snapshot.
//! Attribute policy tests pass explicit credentials instead of using current().
pub mod process {
    pub use crate::{capability, credentials, namespaces::{namespace, pid_ns, user_ns}};
    pub use super::super::HostCwd as Cwd;
    pub const RESERVED_INIT_PID: u64 = 1;
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct ProcessId(pub u64);
    impl ProcessId {
        pub const fn new(id: u64) -> Self { Self(id) }
        pub const fn as_u64(self) -> u64 { self.0 }
    }
    pub struct Process {
        pub cred: credentials::ProcessCredentials,
        pub cwd: Cwd,
        pub namespaces: Namespaces,
    }
    pub struct Namespaces;
    impl Namespaces {
        pub fn space(&self) -> usize { 0 }
        pub fn space_owner(&self) -> user_ns::UserNs { user_ns::UserNs::FIRST }
    }
    std::thread_local! {
        /// The directories of the process this thread is, or none for a
        /// thread of the kernel's own.
        pub static DIRS: core::cell::RefCell<Option<Cwd>> = const { core::cell::RefCell::new(None) };
    }
    pub struct Manager(Process);
    impl Manager {
        pub fn find_process_by_thread(&self, _tid: u64) -> Option<(u64, &Process)> { Some((1, &self.0)) }
    }
    pub struct ManagerGuard(Option<Manager>);
    impl core::ops::Deref for ManagerGuard {
        type Target = Option<Manager>;

        fn deref(&self) -> &Self::Target { &self.0 }
    }
    pub fn manager() -> ManagerGuard {
        let dirs = DIRS.with(|dirs| dirs.borrow().as_ref().map(Cwd::share));
        ManagerGuard(dirs.map(|cwd| {
            Manager(Process { cred: credentials::ProcessCredentials::root(), cwd, namespaces: Namespaces })
        }))
    }
}
pub mod task {
    pub mod park { include!("../../loop-host-tests/src/park.rs"); }
    pub mod thread {
        pub fn current_kill_pending() -> bool { false }
        pub fn current_pid_ns() -> crate::process::pid_ns::PidNs { crate::process::pid_ns::PidNs::FIRST }
        include!("../../ext2-host-tests/src/kill_custody.rs");
    }
    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> {
            super::super::process::DIRS.with(|dirs| dirs.borrow().is_some()).then_some(1)
        }
        pub fn thread_is_user(_tid: u64) -> bool { false }
    }
}
pub mod test_control {
    pub const CRED_ORPHAN: u32 = 32;
    pub fn take(_point: u32, _tid: u64) -> Option<u64> { None }

    /// Op 7's slot, compiled unchanged from the kernel.
    pub mod exec_stall { include!("../../../kernel/src/test_control/exec_stall.rs"); }
    pub static EXEC_STALL: exec_stall::ExecStall = exec_stall::ExecStall::new();
    /// The host's park for a held exec, run on the held thread: it reads
    /// `held()` and returns how the hold ended.
    pub type HostWait = Box<dyn FnOnce(&dyn Fn() -> bool) -> exec_stall::Wait>;
    std::thread_local! {
        /// The process ID of this thread's exec (0: a kernel thread).
        pub static PID: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
        /// What happens while this thread's exec is held. An empty slot
        /// stands for a context that cannot park.
        pub static WAIT: core::cell::RefCell<Option<HostWait>> = const { core::cell::RefCell::new(None) };
    }
    /// The kernel's op 7 point (`test_control::exec_stall`), with this
    /// thread's process ID and wait in place of the scheduler's.
    pub fn exec_stall() -> Result<(), exec_stall::Killed> {
        let pid = PID.with(core::cell::Cell::get);
        EXEC_STALL.hold(pid, |held| match WAIT.with(|wait| wait.borrow_mut().take()) {
            Some(wait) => wait(held),
            None => exec_stall::Wait::Unheld,
        })
    }
}
