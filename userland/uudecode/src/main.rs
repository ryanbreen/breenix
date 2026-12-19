#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    uudecode::main(std::env::args_os())
}
