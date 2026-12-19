#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    mktemp::main(std::env::args_os())
}
