#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    xzless::main(std::env::args_os())
}
