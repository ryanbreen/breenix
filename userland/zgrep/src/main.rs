#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zgrep::main(std::env::args_os())
}
