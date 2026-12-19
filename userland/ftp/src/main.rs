#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ftp::main(std::env::args_os())
}
