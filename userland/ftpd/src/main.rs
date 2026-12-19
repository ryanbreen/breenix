#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ftpd::main(std::env::args_os())
}
