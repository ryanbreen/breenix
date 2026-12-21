#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    expiry::main(std::env::args_os())
}
