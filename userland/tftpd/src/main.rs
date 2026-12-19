#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tftpd::main(std::env::args_os())
}
