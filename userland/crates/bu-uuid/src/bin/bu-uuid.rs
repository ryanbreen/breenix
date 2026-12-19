//! Exercise namespace parsing and both name encodings on captured input.
#![forbid(unsafe_code)]
use std::os::unix::ffi::OsStrExt;
fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    let ns = bu_uuid::Uuid::namespace(args[2].as_bytes()).unwrap();
    let name = args[3].as_bytes();
    println!(
        "{}",
        if args[1] == "3" {
            ns.v3(name)
        } else {
            ns.v5(name)
        }
    );
}
