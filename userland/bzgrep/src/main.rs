#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bzgrep::main(std::env::args_os())
}
