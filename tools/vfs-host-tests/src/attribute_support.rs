//! Scheduler and process lookup shims for the production credential snapshot.
//! Attribute policy tests pass explicit credentials instead of using current().
pub mod process {
    pub use crate::credentials;
    pub use crate::fs::native_namei::SharedWorkingDir as Cwd;
    pub struct Process {
        pub cred: credentials::ProcessCredentials,
        pub cwd: Cwd,
    }
    pub struct Manager;
    impl Manager {
        pub fn find_process_by_thread(&self, _tid: u64) -> Option<(u64, &Process)> { None }
    }
    pub struct ManagerGuard(Option<Manager>);
    impl core::ops::Deref for ManagerGuard {
        type Target = Option<Manager>;

        fn deref(&self) -> &Self::Target { &self.0 }
    }
    pub fn manager() -> ManagerGuard { ManagerGuard(None) }
}
pub mod task {
    pub mod thread {
        pub fn current_kill_pending() -> bool { false }
    }
    pub mod scheduler {
        pub fn current_thread_id() -> Option<u64> { None }
        pub fn thread_is_user(_tid: u64) -> bool { false }
    }
}
pub mod test_control {
    pub const CRED_ORPHAN: u32 = 32;
    pub fn take(_point: u32, _tid: u64) -> Option<u64> { None }
}
