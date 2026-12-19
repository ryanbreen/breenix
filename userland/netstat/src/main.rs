#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    netstat::main(std::env::args_os())
}
