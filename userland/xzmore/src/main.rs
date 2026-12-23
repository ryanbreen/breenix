#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    xzmore::main(std::env::args_os())
}
