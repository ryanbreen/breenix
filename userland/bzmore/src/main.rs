#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bzmore::main(std::env::args_os())
}
