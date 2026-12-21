#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sysctl::main(std::env::args_os())
}
