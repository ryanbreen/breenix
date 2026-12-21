#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    pgrep::main(std::env::args_os())
}
