//! ping6(8): ping with IPv6 as its default.
#![forbid(unsafe_code)]
use std::{ffi::OsString, process::ExitCode};

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    ping::main6(argv, env!("CARGO_PKG_VERSION"))
}
