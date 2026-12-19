#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bracket::main(std::env::args_os())
}
