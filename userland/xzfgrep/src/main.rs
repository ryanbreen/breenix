#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    xzfgrep::main(std::env::args_os())
}
