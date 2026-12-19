#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bzcat::main(std::env::args_os())
}
