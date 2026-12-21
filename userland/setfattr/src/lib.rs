#![forbid(unsafe_code)]
use std::{ffi::OsString, process::ExitCode};

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_xattr::setfattr(argv, env!("CARGO_PKG_VERSION"))
}
