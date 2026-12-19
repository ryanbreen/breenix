#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    findmnt::main(std::env::args_os())
}
