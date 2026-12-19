#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    lastlog::main(std::env::args_os())
}
