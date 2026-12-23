#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    xzgrep::main(std::env::args_os())
}
