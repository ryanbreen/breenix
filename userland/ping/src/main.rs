#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ping::main(std::env::args_os())
}
