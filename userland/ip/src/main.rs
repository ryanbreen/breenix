#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ip::main(std::env::args_os())
}
