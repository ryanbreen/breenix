#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    nsenter::main(std::env::args_os())
}
