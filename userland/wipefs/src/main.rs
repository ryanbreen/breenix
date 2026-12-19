#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    wipefs::main(std::env::args_os())
}
