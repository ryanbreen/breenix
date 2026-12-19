#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sum::main(std::env::args_os())
}
