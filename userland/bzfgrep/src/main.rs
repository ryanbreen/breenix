#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    bzfgrep::main(std::env::args_os())
}
