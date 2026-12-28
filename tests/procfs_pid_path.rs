//! Host coverage for the kernel's allocation-free procfs pathname parser.
#[path = "../kernel/src/process/namespace.rs"]
pub mod namespace;
mod process {
    pub use crate::namespace;
}
#[path = "../kernel/src/fs/procfs/pid_path.rs"]
mod pid_path;
#[path = "../kernel/src/process/comm.rs"]
mod comm;
