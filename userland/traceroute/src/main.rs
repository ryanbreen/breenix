#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    traceroute::main(std::env::args_os())
}
