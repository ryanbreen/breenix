//! Unix account files for the account commands: strict passwd, group, and
//! shadow records, the lckpwdf(3) lock, publication through a scratch file and
//! rename, the edit journal, and the authentication log. Written from
//! POSIX.1-2024 and the passwd(5), group(5), and shadow(5) format
//! descriptions; no implementation source from another system is used.
//!
//! Breenix's own programs (init's reconciliation, the SSH server, and the
//! probes) keep libbreenix's accounts module. Both follow the same file
//! protocol: the `.pwd.lock` record lock, `NAME+` scratch files, and the
//! journal directory under etc. The C-library calls go through bu-sys, so
//! this crate builds the same way on Breenix, Linux, and macOS.
#![forbid(unsafe_code)]
pub mod journal;
pub mod parse;
pub mod policy;
pub mod session;
mod store;
pub use store::*;
