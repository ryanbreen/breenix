#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    arping::main(std::env::args_os())
}
