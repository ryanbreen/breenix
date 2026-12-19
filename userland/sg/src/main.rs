#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sg::main(std::env::args_os())
}
