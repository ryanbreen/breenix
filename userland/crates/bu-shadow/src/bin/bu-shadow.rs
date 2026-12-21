//! Drive the same locked group mutation against rejected fixture roots.
#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bu_shadow::main("groupadd", env!("CARGO_PKG_VERSION"), std::env::args_os())
}
