#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    tftp::main(std::env::args_os())
}
