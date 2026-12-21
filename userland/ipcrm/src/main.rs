#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    ipcrm::main(std::env::args_os())
}
