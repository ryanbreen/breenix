#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    catman::main(std::env::args_os())
}
