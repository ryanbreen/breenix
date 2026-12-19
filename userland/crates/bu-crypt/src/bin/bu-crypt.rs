//! Exercise modular settings directly against the mkpasswd captures.
use std::os::unix::ffi::OsStrExt;
fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    println!(
        "{}",
        bu_crypt::crypt(args[2].as_bytes(), args[1].to_str().unwrap()).unwrap()
    );
}
