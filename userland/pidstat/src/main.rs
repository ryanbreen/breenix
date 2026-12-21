#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pidstat::main(std::env::args_os())
}
