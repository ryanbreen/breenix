#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    more::main(std::env::args_os())
}
