//! newgidmap(1): see `bu_subid::map`, which newuidmap and newgidmap share.
#![forbid(unsafe_code)]
use bu_subid::map::Kind;
use std::{ffi::OsString, process::ExitCode};

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    bu_subid::map::main(Kind::Group, env!("CARGO_PKG_VERSION"), argv)
}
