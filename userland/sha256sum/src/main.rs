#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    sha256sum::main(std::env::args_os())
}
