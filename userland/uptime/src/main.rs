#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    uptime::main(std::env::args_os())
}
