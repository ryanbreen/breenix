//! Queued signals and process record locks. The system calls live in
//! bu_sys::procinfo, with a backend for each host.
pub use super::{ipc::*, sched::*};
pub use bu_sys::procinfo::{record_lock_owner, record_locked, sigqueue};
