//! System V message queues, semaphore sets, and shared memory, now in
//! bu-sys. Kept under these names for the tools that still import them here.
pub use bu_sys::sysinfo::{
    ipc_create, ipc_ctl, ipc_entries, ipc_missing, semaphore_status, Ipc, Query,
};
