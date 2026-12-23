#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    peekfd::main(std::env::args_os())
}
