#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    chown::main(std::env::args_os())
}
