#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    fgrep::main(std::env::args_os())
}
