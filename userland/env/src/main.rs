#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    env::main(std::env::args_os())
}
