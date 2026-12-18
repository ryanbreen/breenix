#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    zfgrep::main(std::env::args_os())
}
