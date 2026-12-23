#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bzegrep::main(std::env::args_os())
}
