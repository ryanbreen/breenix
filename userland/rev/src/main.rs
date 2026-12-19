#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    rev::main(std::env::args_os())
}
