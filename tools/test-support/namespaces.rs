//! The kernel's user and PID namespaces, for a crate of host tests. The crate has
//! `process::{capability, ProcessId}`, `fs::attrs`, `syscall::errno`, and
//! `irq_safe_mutex` already, and shows these three in its `process`.
#![allow(dead_code)]
use crate::process::capability;

#[path = "../../kernel/src/process/namespace.rs"]
pub mod namespace;
#[path = "../../kernel/src/process/pid_ns.rs"]
pub mod pid_ns;
#[path = "../../kernel/src/process/user_ns.rs"]
pub mod user_ns;
