#![forbid(unsafe_code)]
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let mut out = io::stdout().lock();
    let mut args = argv.skip(1);
    for arg in args.by_ref() {
        match arg.as_encoded_bytes() {
            b"--help" | b"-h" => {
                let _=writeln!(out,"Usage: nologin [SHELL-OPTION]...\nRefuse a login and display /etc/nologin.txt when present.\nShell options are ignored. The exit status is always one.");
                return ExitCode::FAILURE;
            }
            b"--version" | b"-V" => {
                let _ = writeln!(
                    out,
                    "{}",
                    bu_diag::version_line("nologin", env!("CARGO_PKG_VERSION"))
                );
                return ExitCode::FAILURE;
            }
            b"-c" | b"--command" | b"--" => break,
            _ => {}
        }
    }
    match std::fs::File::open("/etc/nologin.txt") {
        Ok(mut file) => {
            let _ = io::copy(&mut file, &mut out);
        }
        Err(_) => {
            let _ = writeln!(out, "This account is currently not available.");
        }
    }
    ExitCode::FAILURE
}
